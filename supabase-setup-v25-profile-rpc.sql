-- v25: 个人主页聚合数据单次 RPC（只读聚合，纯增量函数，不新建表、不改 RLS）
-- 说明：函数仅供 service_role（Edge Function 后端）调用；已对 public/anon/authenticated 撤销执行权限。
create or replace function public.profile_bootstrap_bundle(
  p_account_id uuid,
  p_handle text default '',
  p_token_hash text default ''
) returns jsonb
language plpgsql
stable
security definer
set search_path = public
as $$
declare
  v_me public.accounts%rowtype;
  v_target public.accounts%rowtype;
  v_is_self boolean;
  v_scores jsonb;
  v_best_score numeric;
  v_rank int;
begin
  select * into v_me from public.accounts where id = p_account_id and role <> 'deleted' limit 1;
  if not found then
    return jsonb_build_object('ok', false, 'error', '会话无效');
  end if;

  if coalesce(trim(p_handle), '') = '' or lower(trim(p_handle)) = lower(coalesce(v_me.handle, '')) then
    v_target := v_me;
  else
    select * into v_target from public.accounts where lower(handle) = lower(trim(p_handle)) and role <> 'deleted' limit 1;
    if not found then
      return jsonb_build_object('ok', false, 'error', '主页不存在');
    end if;
  end if;

  v_is_self := (v_target.id = v_me.id);

  select coalesce(jsonb_agg(jsonb_build_object('score', s.score, 'accuracy', s.accuracy, 'qcount', s.qcount, 'created_at', s.created_at) order by s.score desc), '[]'::jsonb)
    into v_scores
  from (select score, accuracy, qcount, created_at from public.class12_scores where account_id = v_target.id order by score desc limit 50) s;

  if jsonb_array_length(v_scores) > 0 then
    v_best_score := (v_scores -> 0 ->> 'score')::numeric;
    select count(*)::int + 1 into v_rank from public.class12_scores where score > v_best_score;
  else
    v_rank := null;
  end if;

  return jsonb_build_object(
    'ok', true,
    'serverTime', now(),
    'me', to_jsonb(v_me),
    'target', to_jsonb(v_target),
    'isSelf', v_is_self,
    'contacts', (select coalesce(jsonb_agg(jsonb_build_object('kind', kind, 'value', value)), '[]'::jsonb) from public.account_contacts where account_id = v_target.id),
    'identities', (select coalesce(jsonb_agg(jsonb_build_object('kind', kind, 'wb_uid', wb_uid)), '[]'::jsonb) from public.account_identities where account_id = v_target.id),
    'followers', (select count(*)::int from public.follows where following_id = (v_target.id)::text),
    'following', (select count(*)::int from public.follows where follower_id = (v_target.id)::text),
    'isFollowing', case when v_is_self then false else exists(select 1 from public.follows where follower_id = (v_me.id)::text and following_id = (v_target.id)::text) end,
    'sessions', case when v_is_self then (
      select coalesce(jsonb_agg(jsonb_build_object('id', s.id, 'created_at', s.created_at, 'expires_at', s.expires_at, 'user_agent', s.user_agent, 'isCurrent', (s.token_hash = p_token_hash)) order by s.created_at desc), '[]'::jsonb)
      from (select id, token_hash, created_at, expires_at, user_agent from public.auth_sessions where account_id = v_me.id and revoked_at is null order by created_at desc limit 20) s
    ) else '[]'::jsonb end,
    'scores', v_scores,
    'scoreRank', v_rank,
    'rooms', (select coalesce(jsonb_agg(jsonb_build_object('code', r.code, 'title', r.title, 'status', r.status, 'viewer_count', r.viewer_count, 'started_at', r.started_at) order by r.started_at desc nulls last), '[]'::jsonb) from (select code, title, status, viewer_count, started_at from public.live_rooms where host_id = v_target.id and status = 'live' order by started_at desc limit 5) r),
    'replays', (select coalesce(jsonb_agg(jsonb_build_object('id', p.id, 'title', p.title, 'duration_sec', p.duration_sec, 'file_url', p.file_url, 'code', p.code, 'created_at', p.created_at) order by p.created_at desc), '[]'::jsonb) from (select id, title, duration_sec, file_url, code, created_at from public.live_replays where host_id = v_target.id order by created_at desc limit 8) p),
    'supAdmins', (select coalesce(jsonb_agg(jsonb_build_object('id', a.id, 'username', a.username, 'handle', a.handle, 'avatar_url', a.avatar_url, 'bio', a.bio, 'role', a.role, 'created_at', a.created_at) order by a.created_at asc), '[]'::jsonb) from (select id, username, handle, avatar_url, bio, role, created_at from public.accounts where role = 'super_admin' order by created_at asc) a),
    'admins', (select coalesce(jsonb_agg(jsonb_build_object('id', a.id, 'username', a.username, 'handle', a.handle, 'avatar_url', a.avatar_url, 'bio', a.bio, 'role', a.role, 'created_at', a.created_at) order by a.created_at asc), '[]'::jsonb) from (select id, username, handle, avatar_url, bio, role, created_at from public.accounts where role = 'admin' order by created_at asc limit 500) a),
    'users', (select coalesce(jsonb_agg(jsonb_build_object('id', a.id, 'username', a.username, 'handle', a.handle, 'avatar_url', a.avatar_url, 'bio', a.bio, 'role', a.role, 'created_at', a.created_at) order by a.created_at desc), '[]'::jsonb) from (select id, username, handle, avatar_url, bio, role, created_at from public.accounts where role = 'user' order by created_at desc limit 1000) a),
    'pendingApp', case when v_me.role = 'user' then (
      select to_jsonb(x) from (select id, status, created_at, reason from public.admin_applications where account_id = v_me.id and status = 'pending' limit 1) x
    ) else null end,
    'auditLogs', case when v_is_self then (
      select coalesce(jsonb_agg(jsonb_build_object('id', l.id, 'action', l.action, 'detail', l.detail, 'user_agent', l.user_agent, 'created_at', l.created_at) order by l.created_at desc), '[]'::jsonb)
      from (select id, action, detail, user_agent, created_at from public.account_audit_logs where account_id = v_me.id order by created_at desc limit 30) l
    ) else null end,
    'flFollowing', (
      select coalesce(jsonb_agg(jsonb_build_object('id', u.id, 'username', u.username, 'handle', u.handle, 'avatar_url', u.avatar_url, 'bio', u.bio)), '[]'::jsonb)
      from (select u.id, u.username, u.handle, u.avatar_url, u.bio from public.follows f join public.accounts u on u.id::text = f.following_id::text where f.follower_id = v_target.id::text limit 100) u
    ),
    'flFollowers', (
      select coalesce(jsonb_agg(jsonb_build_object('id', u.id, 'username', u.username, 'handle', u.handle, 'avatar_url', u.avatar_url, 'bio', u.bio)), '[]'::jsonb)
      from (select u.id, u.username, u.handle, u.avatar_url, u.bio from public.follows f join public.accounts u on u.id::text = f.follower_id::text where f.following_id = v_target.id::text limit 100) u
    )
  );
end;
$$;

revoke all on function public.profile_bootstrap_bundle(uuid, text, text) from public, anon, authenticated;
grant execute on function public.profile_bootstrap_bundle(uuid, text, text) to service_role;

create index if not exists idx_messages_sender_created on public.messages (sender_id, created_at desc);
create index if not exists idx_public_messages_sender_created on public.public_messages (sender_id, created_at desc);
create index if not exists idx_group_messages_sender_created on public.group_messages (sender_id, created_at desc);

notify pgrst, 'reload schema';
