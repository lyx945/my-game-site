-- v29: 聊天会话聚合接口（后端专用 RPC）+ 群表/AI 配置 RLS 收紧 + 撤回时限与触发器对齐
-- 前端通过 auth-bridge 调用，auth-bridge 先校验会话令牌与角色，再以 service_role 调用本 RPC。

-- 1) 索引：加速私聊会话聚合、未读统计、群最后消息与全局聊天搜索
create index if not exists messages_sender_id_idx on public.messages (sender_id);
create index if not exists messages_receiver_unread_idx on public.messages (receiver_id, created_at desc) where read_at is null;
create index if not exists messages_room_created_idx on public.messages (room_id, created_at desc, id desc);
create index if not exists group_messages_group_created_idx on public.group_messages (group_id, created_at desc, id desc);
create index if not exists group_members_user_idx on public.group_members (user_id, group_id);

-- 2) 会话聚合：一次返回私聊最近会话（对方资料+最后消息+未读数）、我加入的群（最后消息）与大厅最后一条
create or replace function public.chat_conversations_bundle(p_uid uuid)
returns jsonb
language sql stable security definer set search_path = public
as $$
  with priv_base as (
    select m.id, m.room_id, m.content, m.msg_type, m.file_name, m.file_url, m.voice_duration,
           m.revoked_at, m.created_at, m.read_at, m.sender_id, m.receiver_id,
           case when m.sender_id = p_uid::text then m.receiver_id else m.sender_id end as peer_id
    from public.messages m
    where m.sender_id = p_uid::text or m.receiver_id = p_uid::text
  ),
  last_priv as (
    select distinct on (room_id) *
    from priv_base
    order by room_id, created_at desc, id desc
  ),
  unread_agg as (
    select m.sender_id as peer_id, count(*)::int as c
    from public.messages m
    where m.receiver_id = p_uid::text and m.read_at is null and m.revoked_at is null
    group by m.sender_id
  ),
  priv_rows as (
    select jsonb_build_object(
      'peer_id', lp.peer_id,
      'username', a.username,
      'role', a.role,
      'avatar_url', coalesce(a.avatar_url, ''),
      'handle', coalesce(a.handle, ''),
      'room_id', lp.room_id,
      'last_at', lp.created_at,
      'last_id', lp.id,
      'last_content', case when lp.revoked_at is not null then '[消息已撤回]' else left(coalesce(lp.content, ''), 80) end,
      'last_msg_type', coalesce(lp.msg_type, 'text'),
      'last_file_name', coalesce(lp.file_name, ''),
      'last_voice', lp.voice_duration,
      'mine_last', (lp.sender_id = p_uid::text),
      'unread', coalesce(ua.c, 0)
    ) as j, lp.created_at as sort_at
    from last_priv lp
    join public.accounts a on a.id::text = lp.peer_id and a.role <> 'deleted'
    left join unread_agg ua on ua.peer_id = lp.peer_id
    order by lp.created_at desc
    limit 60
  ),
  grp_rows as (
    select jsonb_build_object(
      'id', g.id,
      'group_no', g.group_no,
      'name', g.name,
      'owner_id', g.owner_id,
      'avatar_url', coalesce(g.avatar_url, ''),
      'created_at', g.created_at,
      'my_role', gm.role,
      'last_at', coalesce(lm.created_at, g.created_at),
      'last_msg_at', lm.created_at,
      'last_content', case when lm.revoked_at is not null then '[消息已撤回]' when lm.id is null then '群号 ' || g.group_no || ' · 点击开始聊天' else left(coalesce(lm.content, ''), 80) end,
      'last_msg_type', coalesce(lm.msg_type, 'text'),
      'last_file_name', coalesce(lm.file_name, ''),
      'last_sender_name', coalesce(lm.sender_nickname, '')
    ) as j, coalesce(lm.created_at, g.created_at) as sort_at
    from public.groups g
    join public.group_members gm on gm.group_id = g.id and gm.user_id = p_uid::text
    left join lateral (
      select m.id, m.content, m.msg_type, m.file_name, m.created_at, m.revoked_at, m.sender_nickname
      from public.group_messages m
      where m.group_id = g.id
      order by m.created_at desc, m.id desc
      limit 1
    ) lm on true
  )
  select jsonb_build_object(
    'ok', true,
    'serverTime', now(),
    'private', coalesce((select jsonb_agg(j order by sort_at desc) from priv_rows), '[]'::jsonb),
    'groups', coalesce((select jsonb_agg(j order by sort_at desc) from grp_rows), '[]'::jsonb),
    'lobbyLast', (
      select to_jsonb(x) from (
        select content, sender_name, created_at, msg_type, file_name,
               (revoked_at is not null) as revoked
        from public.public_messages order by created_at desc, id desc limit 1
      ) x
    )
  );
$$;

revoke all on function public.chat_conversations_bundle(uuid) from public, anon, authenticated;
grant execute on function public.chat_conversations_bundle(uuid) to service_role;

-- 3) 群与群成员 RLS：取消“匿名任意写”，同时保留建群、入群、邀请、踢人、群分享查询流程
drop policy if exists groups_all_all on public.groups;
drop policy if exists groups_del_del on public.groups;
drop policy if exists groups_select_all on public.groups;
create policy groups_select_all on public.groups for select to anon, authenticated using (true);
drop policy if exists groups_insert_own on public.groups;
drop policy if exists groups_update_mgr on public.groups;
drop policy if exists groups_delete_owner on public.groups;
create policy groups_insert_own on public.groups for insert to anon, authenticated
  with check (public.crs_session_account_id() is not null and (owner_id = public.crs_session_account_id()::text or public.crs_is_admin()));
create policy groups_update_mgr on public.groups for update to anon, authenticated
  using (public.crs_is_group_manager(id) or public.crs_is_admin())
  with check (public.crs_is_group_manager(id) or public.crs_is_admin());
create policy groups_delete_owner on public.groups for delete to anon, authenticated
  using (owner_id = public.crs_session_account_id()::text or public.crs_is_admin());

create or replace function public.groups_guard_owner_change() returns trigger
language plpgsql security definer set search_path = public
as $$
begin
  if auth.role() = 'service_role' then return new; end if;
  if new.owner_id is distinct from old.owner_id
     and not (old.owner_id = public.crs_session_account_id()::text or public.crs_is_admin()) then
    raise exception '只有群主或平台管理员可以转让群主';
  end if;
  return new;
end;
$$;
drop trigger if exists groups_guard_owner on public.groups;
create trigger groups_guard_owner before update on public.groups
  for each row execute function public.groups_guard_owner_change();

drop policy if exists group_members_all_all on public.group_members;
drop policy if exists group_members_del_del on public.group_members;
drop policy if exists group_members_select_all on public.group_members;
create policy group_members_select_all on public.group_members for select to anon, authenticated using (true);
drop policy if exists group_members_insert_scoped on public.group_members;
drop policy if exists group_members_update_scoped on public.group_members;
drop policy if exists group_members_delete_scoped on public.group_members;
create policy group_members_insert_scoped on public.group_members for insert to anon, authenticated
  with check (
    public.crs_session_account_id() is not null and (
      (user_id = public.crs_session_account_id()::text and role = 'member')
      or public.crs_is_group_manager(group_id)
      or public.crs_is_admin()
    )
  );
create policy group_members_update_scoped on public.group_members for update to anon, authenticated
  using (user_id = public.crs_session_account_id()::text or public.crs_is_group_manager(group_id) or public.crs_is_admin())
  with check (user_id = public.crs_session_account_id()::text or public.crs_is_group_manager(group_id) or public.crs_is_admin());
create policy group_members_delete_scoped on public.group_members for delete to anon, authenticated
  using (user_id = public.crs_session_account_id()::text or public.crs_is_group_manager(group_id) or public.crs_is_admin());

create or replace function public.group_members_guard_role() returns trigger
language plpgsql security definer set search_path = public
as $$
begin
  if auth.role() = 'service_role' then return new; end if;
  if tg_op = 'UPDATE' and new.role is distinct from old.role
     and not (public.crs_is_group_manager(old.group_id) or public.crs_is_admin()) then
    raise exception '只有群主或群管理员可以调整成员角色';
  end if;
  if tg_op = 'UPDATE' and new.group_id is distinct from old.group_id then
    raise exception '不能修改成员所属群';
  end if;
  return new;
end;
$$;
drop trigger if exists group_members_guard_role_trg on public.group_members;
create trigger group_members_guard_role_trg before update on public.group_members
  for each row execute function public.group_members_guard_role();

-- group_join_requests 同样去掉匿名任意改删，但保留申请人本人、群主/群管审批
drop policy if exists group_join_requests_all_all on public.group_join_requests;
drop policy if exists group_join_requests_del_del on public.group_join_requests;
do $$
declare r record;
begin
  for r in select policyname from pg_policies where schemaname='public' and tablename='group_join_requests' and cmd in ('ALL','INSERT','UPDATE','DELETE') loop
    execute format('drop policy %I on public.group_join_requests', r.policyname);
  end loop;
end $$;
create policy group_join_requests_select on public.group_join_requests for select to anon, authenticated
  using (user_id = public.crs_session_account_id()::text or public.crs_is_group_manager(group_id) or public.crs_is_admin());
create policy group_join_requests_insert on public.group_join_requests for insert to anon, authenticated
  with check (public.crs_session_account_id() is not null and user_id = public.crs_session_account_id()::text);
create policy group_join_requests_update on public.group_join_requests for update to anon, authenticated
  using (public.crs_is_group_manager(group_id) or public.crs_is_admin() or user_id = public.crs_session_account_id()::text)
  with check (public.crs_is_group_manager(group_id) or public.crs_is_admin() or user_id = public.crs_session_account_id()::text);
create policy group_join_requests_delete on public.group_join_requests for delete to anon, authenticated
  using (public.crs_is_group_manager(group_id) or public.crs_is_admin() or user_id = public.crs_session_account_id()::text);

-- group_requests：不再用于新建审批；保留本人可读、管理员清理
drop policy if exists group_requests_all_all on public.group_requests;
drop policy if exists group_requests_del_del on public.group_requests;
do $$
declare r record;
begin
  for r in select policyname from pg_policies where schemaname='public' and tablename='group_requests' and cmd in ('ALL','INSERT','UPDATE','DELETE') loop
    execute format('drop policy %I on public.group_requests', r.policyname);
  end loop;
end $$;
create policy group_requests_select_own_or_admin on public.group_requests for select to anon, authenticated
  using (applicant_id = public.crs_session_account_id()::text or public.crs_is_admin());
create policy group_requests_admin_write on public.group_requests for update to anon, authenticated
  using (public.crs_is_admin()) with check (public.crs_is_admin());
create policy group_requests_admin_delete on public.group_requests for delete to anon, authenticated
  using (public.crs_is_admin());

-- AI 配置与用量：读取公开保留，切换模型/删用量仅管理员（后端接口也会再校验）
drop policy if exists ai_model_config_update_admin on public.ai_model_config;
create policy ai_model_config_update_admin on public.ai_model_config for update to anon, authenticated
  using (public.crs_is_admin()) with check (public.crs_is_admin());
drop policy if exists ai_usage_log_delete on public.ai_usage_log;
create policy ai_usage_log_delete_admin on public.ai_usage_log for delete to anon, authenticated
  using (public.crs_is_admin());
drop policy if exists ai_usage_log_select on public.ai_usage_log;
create policy ai_usage_log_select_admin on public.ai_usage_log for select to anon, authenticated using (public.crs_is_admin());
drop policy if exists ai_usage_log_insert on public.ai_usage_log;
create policy ai_usage_log_insert on public.ai_usage_log for insert to anon, authenticated
  with check (public.crs_session_account_id() is not null);

-- 4) 撤回触发器：前端与数据库统一为 2 分钟；管理员/后端 service_role 审核撤回不受 2 分钟限制
create or replace function public.crs_guard_chat_update() returns trigger
language plpgsql security definer set search_path = public, extensions
as $$
declare
  o jsonb := to_jsonb(old);
  n jsonb := to_jsonb(new);
  v_uid text := public.crs_session_account_id()::text;
  v_admin boolean := public.crs_is_admin() or auth.role() = 'service_role';
  v_is_service boolean := auth.role() = 'service_role';
  v_allowed text[] := array['revoked_at','content','file_url','file_name','reply_to','reply_preview','updated_at'];
begin
  if tg_table_name = 'messages' then
    v_allowed := v_allowed || array['read_at','invite_status'];
  elsif tg_table_name = 'group_messages' then
    v_allowed := v_allowed || array['status'];
  end if;

  if (o - v_allowed) is distinct from (n - v_allowed) then
    raise exception '字段不允许修改';
  end if;

  if (o->'revoked_at') is distinct from (n->'revoked_at') then
    if not (v_admin or (o->>'sender_id') = v_uid) then
      raise exception '只有消息发送者本人可以撤回';
    end if;
    if (o->>'revoked_at') is not null or (n->>'revoked_at') is null then
      raise exception '撤回状态不可撤销或重复撤回';
    end if;
    if not (v_admin or v_is_service) and (o->>'created_at')::timestamptz < now() - interval '2 minutes' then
      raise exception '超过可撤回时限（2 分钟）';
    end if;
  end if;

  if (o->'content') is distinct from (n->'content')
     or (o->'file_url') is distinct from (n->'file_url')
     or (o->'file_name') is distinct from (n->'file_name')
     or (o->'reply_to') is distinct from (n->'reply_to')
     or (o->'reply_preview') is distinct from (n->'reply_preview') then
    if n->>'content' is distinct from '[已撤回]' or (n->>'revoked_at') is null
       or not (v_admin or (o->>'sender_id') = v_uid) then
      raise exception '正文内容不可编辑，仅允许撤回';
    end if;
  end if;

  if tg_table_name = 'messages' and (o->'read_at') is distinct from (n->'read_at') then
    if not (v_admin or (o->>'receiver_id') = v_uid) then
      raise exception '只有接收者可以标记已读';
    end if;
  end if;

  if tg_table_name = 'messages' and (o->'invite_status') is distinct from (n->'invite_status') then
    if not (v_admin or (o->>'receiver_id') = v_uid) then
      raise exception '只有被邀请者可以处理邀请';
    end if;
  end if;

  if tg_table_name = 'group_messages' and (o->'status') is distinct from (n->'status') then
    if not (v_admin or public.crs_is_group_manager((o->>'group_id')::uuid)) then
      raise exception '只有群主或管理员可以审批申请';
    end if;
  end if;

  return new;
end;
$$;

notify pgrst, 'reload schema';
