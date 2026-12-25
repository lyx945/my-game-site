-- v26: 聊天三表基于会话请求头的 RLS 与防篡改触发器（不新建表，不限制公开 SELECT）
-- 说明：chat.html / live.html 的 Supabase 客户端统一附带 x-crs-session 请求头；数据库据此识别会话本人。

create or replace function public.crs_session_account_id() returns uuid
language sql stable security definer set search_path = public, extensions
as $$
  select s.account_id
  from public.auth_sessions s
  join public.accounts a on a.id = s.account_id
  cross join lateral (
    select case when coalesce(current_setting('request.headers', true), '') like '{%'
                then (current_setting('request.headers', true)::jsonb) ->> 'x-crs-session'
                else null end as tok
  ) h
  where nullif(h.tok, '') is not null
    and s.token_hash = encode(digest(h.tok, 'sha256'), 'hex')
    and s.revoked_at is null
    and s.expires_at > now()
    and a.disabled_at is null
    and a.role <> 'deleted'
  limit 1;
$$;

create or replace function public.crs_is_admin() returns boolean
language sql stable security definer set search_path = public, extensions
as $$
  select coalesce((select a.role in ('admin', 'super_admin') from public.accounts a where a.id = public.crs_session_account_id() limit 1), false);
$$;

create or replace function public.crs_can_post_group(p_group uuid) returns boolean
language sql stable security definer set search_path = public, extensions
as $$
  select public.crs_session_account_id() is not null and exists (
    select 1 from public.group_members gm
    where gm.group_id = p_group
      and gm.user_id = public.crs_session_account_id()::text
      and (gm.muted_until is null or gm.muted_until <= now())
  );
$$;

create or replace function public.crs_is_group_manager(p_group uuid) returns boolean
language sql stable security definer set search_path = public, extensions
as $$
  select public.crs_session_account_id() is not null and (
    exists (
      select 1 from public.group_members gm
      where gm.group_id = p_group
        and gm.user_id = public.crs_session_account_id()::text
        and gm.role in ('owner', 'admin')
    ) or exists (
      select 1 from public.groups g
      where g.id = p_group and g.owner_id = public.crs_session_account_id()::text
    )
  );
$$;

revoke all on function public.crs_session_account_id() from public;
revoke all on function public.crs_is_admin() from public;
revoke all on function public.crs_can_post_group(uuid) from public;
revoke all on function public.crs_is_group_manager(uuid) from public;
grant execute on function public.crs_session_account_id() to anon, authenticated, service_role;
grant execute on function public.crs_is_admin() to anon, authenticated, service_role;
grant execute on function public.crs_can_post_group(uuid) to anon, authenticated, service_role;
grant execute on function public.crs_is_group_manager(uuid) to anon, authenticated, service_role;

create or replace function public.crs_guard_chat_update() returns trigger
language plpgsql security definer set search_path = public, extensions
as $$
declare
  o jsonb := to_jsonb(old);
  n jsonb := to_jsonb(new);
  v_uid text := public.crs_session_account_id()::text;
  v_admin boolean := public.crs_is_admin();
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
    if (o->>'created_at')::timestamptz < now() - interval '15 minutes' then
      raise exception '超过可撤回时限';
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

drop trigger if exists crs_guard_messages_update on public.messages;
create trigger crs_guard_messages_update before update on public.messages
  for each row execute function public.crs_guard_chat_update();

drop trigger if exists crs_guard_group_messages_update on public.group_messages;
create trigger crs_guard_group_messages_update before update on public.group_messages
  for each row execute function public.crs_guard_chat_update();

-- 私聊 messages
revoke update, delete on public.messages from anon, authenticated, public;
grant update (revoked_at, content, file_url, file_name, reply_to, reply_preview, read_at, invite_status) on public.messages to anon, authenticated;

drop policy if exists messages_insert on public.messages;
drop policy if exists messages_update on public.messages;
drop policy if exists messages_delete on public.messages;

create policy messages_insert on public.messages for insert to anon, authenticated
with check (
  public.crs_session_account_id() is not null
  and coalesce(length(content), 0) <= 4000
  and (
    (
      sender_id = public.crs_session_account_id()::text
      and receiver_id is not null
      and room_id = least(sender_id, receiver_id) || '__' || greatest(sender_id, receiver_id)
    )
    or (
      sender_id = '00000000-0000-0000-0000-000000000042'
      and receiver_id = public.crs_session_account_id()::text
      and room_id = least(sender_id, receiver_id) || '__' || greatest(sender_id, receiver_id)
    )
  )
);

create policy messages_update on public.messages for update to anon, authenticated
using (
  sender_id = public.crs_session_account_id()::text
  or receiver_id = public.crs_session_account_id()::text
  or public.crs_is_admin()
)
with check (
  sender_id = public.crs_session_account_id()::text
  or receiver_id = public.crs_session_account_id()::text
  or public.crs_is_admin()
);

-- 大厅 public_messages（公开读保留；客户端禁止 update/delete；公告转换只走服务端）
revoke update, delete on public.public_messages from anon, authenticated, public;
drop policy if exists public_messages_insert on public.public_messages;
drop policy if exists public_messages_update on public.public_messages;
drop policy if exists public_messages_delete on public.public_messages;

create policy public_messages_insert on public.public_messages for insert to anon, authenticated
with check (
  (
    public.crs_session_account_id() is not null
    and sender_id = public.crs_session_account_id()::text
    and source_announcement_id is null
    and coalesce(is_from_announcement, false) = false
    and coalesce(length(content), 0) <= 4000
    and (
      (public.crs_is_admin() and sender_kind in ('admin', 'account'))
      or (not public.crs_is_admin() and sender_kind = 'account')
    )
  )
  or (
    public.crs_session_account_id() is not null
    and sender_id = '00000000-0000-0000-0000-000000000042'
    and sender_kind = 'ai'
    and source_announcement_id is null
  )
  or (
    sender_kind = 'guest'
    and sender_id like 'g-%'
    and (msg_type is null or msg_type = 'text')
    and file_url is null
    and content is not null
    and length(content) between 1 and 2000
    and source_announcement_id is null
    and coalesce(is_from_announcement, false) = false
  )
);

-- 群聊 group_messages
revoke update, delete on public.group_messages from anon, authenticated, public;
grant update (revoked_at, content, file_url, file_name, reply_to, reply_preview, status) on public.group_messages to anon, authenticated;

drop policy if exists group_messages_all_all on public.group_messages;
drop policy if exists group_messages_del_del on public.group_messages;
drop policy if exists group_messages_select_all on public.group_messages;
drop policy if exists group_messages_insert on public.group_messages;
drop policy if exists group_messages_update on public.group_messages;

create policy group_messages_select_all on public.group_messages for select to anon, authenticated using (true);

create policy group_messages_insert on public.group_messages for insert to anon, authenticated
with check (
  public.crs_session_account_id() is not null
  and coalesce(length(content), 0) <= 4000
  and (sender_id = public.crs_session_account_id()::text or sender_id = '00000000-0000-0000-0000-000000000042')
  and (
    (msg_type = 'join_request' and sender_id = public.crs_session_account_id()::text)
    or public.crs_can_post_group(group_id)
  )
);

create policy group_messages_update on public.group_messages for update to anon, authenticated
using (
  sender_id = public.crs_session_account_id()::text
  or public.crs_is_admin()
  or public.crs_is_group_manager(group_id)
)
with check (
  sender_id = public.crs_session_account_id()::text
  or public.crs_is_admin()
  or public.crs_is_group_manager(group_id)
);

notify pgrst, 'reload schema';
