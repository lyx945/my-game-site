-- v30: 直播权限、回放隐私、中转额度闸门与僵尸房自愈（不新建表）
-- 所有直播写操作必须经 auth-bridge 校验会话/房主身份后以 service_role 执行；公开读保留给大厅/主页/诊断。

create index if not exists idx_live_rooms_host_status on public.live_rooms (host_id, status);
create index if not exists idx_live_participants_user_room on public.live_participants (user_id, room_id);
create index if not exists idx_live_replays_room on public.live_replays (room_id);
create index if not exists idx_relay_usage_month on public.relay_usage (month);

alter table public.live_rooms add column if not exists transport text not null default 'p2p';
do $$
begin
  if not exists (select 1 from pg_constraint where conname='live_rooms_transport_check') then
    alter table public.live_rooms add constraint live_rooms_transport_check check (transport in ('p2p','sfu'));
  end if;
end $$;

-- 僵尸房自动结算：心跳停止超过 120 秒的直播统一标为 ended，释放全服 3 场上限
create or replace function public.live_settle_stale_rooms() returns int
language plpgsql security definer set search_path = public
as $$
declare v_n int;
begin
  update public.live_rooms
     set status='ended', ended_at=now()
   where status='live' and last_heartbeat < now() - interval '120 seconds';
  get diagnostics v_n = row_count;
  return v_n;
end;
$$;
revoke all on function public.live_settle_stale_rooms() from public, anon, authenticated;
grant execute on function public.live_settle_stale_rooms() to service_role;

-- 从回放 file_url 中解析 storage 对象路径（供签发临时访问 URL 使用）
create or replace function public.live_replay_object_path(p_url text) returns text
language sql immutable as $$
  select nullif(substring(coalesce(p_url,'') from '/live-replays/([^?]+)$'), '');
$$;
revoke all on function public.live_replay_object_path(text) from public, anon, authenticated;
grant execute on function public.live_replay_object_path(text) to service_role;

-- 1) 回收匿名/登录用户的直接写权限（心跳、下播、弹幕、参与者、回放、额度写入全部走服务端）
revoke insert, update, delete on public.live_rooms from anon, authenticated;
revoke insert, update, delete on public.live_messages from anon, authenticated;
revoke insert, update, delete on public.live_participants from anon, authenticated;
revoke insert, update, delete on public.live_replays from anon, authenticated;
revoke insert, update, delete on public.live_diag_reports from anon, authenticated;
revoke insert, update, delete on public.relay_usage from anon, authenticated;
revoke delete on public.live_rooms from public;
revoke delete on public.live_messages from public;
revoke delete on public.live_participants from public;
revoke delete on public.live_replays from public;
revoke delete on public.live_diag_reports from public;
revoke delete on public.relay_usage from public;

-- 2) 统一 RLS 策略（公开读 / 本人与管理可读 / 管理可清理）
drop policy if exists "anon insert live_rooms" on public.live_rooms;
drop policy if exists "anon update live_rooms" on public.live_rooms;
drop policy if exists "anon delete live_rooms" on public.live_rooms;
drop policy if exists "anon insert live_messages" on public.live_messages;
drop policy if exists "anon delete live_messages" on public.live_messages;
drop policy if exists "anon select live_participants" on public.live_participants;
drop policy if exists "anon insert live_participants" on public.live_participants;
drop policy if exists "anon update live_participants" on public.live_participants;
drop policy if exists "anon delete live_participants" on public.live_participants;
drop policy if exists "anon select live_replays" on public.live_replays;
drop policy if exists "anon insert live_replays" on public.live_replays;
drop policy if exists "anon delete live_replays" on public.live_replays;
drop policy if exists "anon insert live_diag_reports" on public.live_diag_reports;
drop policy if exists "anon insert relay_usage" on public.relay_usage;
drop policy if exists "anon select relay_usage" on public.relay_usage;
drop policy if exists "anon update relay_usage" on public.relay_usage;

create policy live_participants_select_own_or_admin on public.live_participants for select to anon, authenticated
  using (user_id::text = public.crs_session_account_id()::text or public.crs_is_admin());
create policy live_replays_select_authorized on public.live_replays for select to anon, authenticated
  using (
    host_id::text = public.crs_session_account_id()::text
    or public.crs_is_admin()
    or exists (select 1 from public.live_participants lp
               where lp.room_id = public.live_replays.room_id
                 and lp.user_id::text = public.crs_session_account_id()::text)
  );
create policy live_diag_reports_select_own_or_admin on public.live_diag_reports for select to anon, authenticated
  using (user_id::text = public.crs_session_account_id()::text or public.crs_is_admin());
create policy live_diag_reports_insert_own on public.live_diag_reports for insert to anon, authenticated
  with check (public.crs_session_account_id() is not null and user_id::text = public.crs_session_account_id()::text);
create policy relay_usage_select_own_or_admin on public.relay_usage for select to anon, authenticated
  using (
    public.crs_is_admin()
    or exists (select 1 from public.live_rooms r
               where r.id = public.relay_usage.room_id
                 and r.host_id::text = public.crs_session_account_id()::text)
  );

-- 3) 回放存储桶改为私有：只能用服务端签发的临时链接读取/上传
update storage.buckets set public=false, file_size_limit=52428800
 where id='live-replays';
drop policy if exists "anon select live replay files" on storage.objects;
drop policy if exists "anon insert live replay files" on storage.objects;
drop policy if exists "anon delete live replay files" on storage.objects;

-- 4) 中转计量 RPC 仅允许 service_role 调用；relay_quota 公开只读聚合值供界面展示
revoke all on function public.relay_add(uuid, bigint, text) from public, anon, authenticated;
grant execute on function public.relay_add(uuid, bigint, text) to service_role;
grant execute on function public.relay_quota() to anon, authenticated, service_role;

notify pgrst, 'reload schema';
