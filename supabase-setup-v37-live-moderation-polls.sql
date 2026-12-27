-- v37 · 直播房间治理（禁言 / 房管 / 屏蔽词）+ 投票互动 + 直播封面
-- 权威状态在服务端（auth-bridge live_mod_action / live_poll_action / live_danmu_send 校验）；
-- 公开读供房间 UI；写操作一律 service_role；新表均带「本人或管理」delete 策略（项目约定）。

BEGIN;

-- 禁言（本场；until 为空表示本场一直禁言）
create table if not exists public.live_room_mutes (
  id bigint generated always as identity primary key,
  room_id uuid not null references public.live_rooms(id) on delete cascade,
  user_id uuid not null,
  user_name text not null default '',
  by_name text not null default '',
  until timestamptz,
  created_at timestamptz not null default now(),
  unique (room_id, user_id)
);
create index if not exists idx_live_room_mutes_room on public.live_room_mutes (room_id);

-- 房管
create table if not exists public.live_room_mods (
  id bigint generated always as identity primary key,
  room_id uuid not null references public.live_rooms(id) on delete cascade,
  user_id uuid not null,
  user_name text not null default '',
  created_at timestamptz not null default now(),
  unique (room_id, user_id)
);
create index if not exists idx_live_room_mods_room on public.live_room_mods (room_id);

-- 投票
create table if not exists public.live_polls (
  id bigint generated always as identity primary key,
  room_id uuid not null references public.live_rooms(id) on delete cascade,
  question text not null,
  options jsonb not null default '[]'::jsonb,
  active boolean not null default true,
  created_by uuid,
  created_at timestamptz not null default now(),
  closed_at timestamptz
);
create index if not exists idx_live_polls_room on public.live_polls (room_id, active);

create table if not exists public.live_poll_votes (
  id bigint generated always as identity primary key,
  poll_id bigint not null references public.live_polls(id) on delete cascade,
  user_id uuid not null,
  option_idx int not null,
  created_at timestamptz not null default now(),
  unique (poll_id, user_id)
);
create index if not exists idx_live_poll_votes_poll on public.live_poll_votes (poll_id);

-- 房间扩展列：屏蔽词（逗号/空格分隔）与封面（data URL）
alter table public.live_rooms add column if not exists dm_keywords text not null default '';
alter table public.live_rooms add column if not exists cover text;

-- RLS：公开读
alter table public.live_room_mutes enable row level security;
alter table public.live_room_mods enable row level security;
alter table public.live_polls enable row level security;
alter table public.live_poll_votes enable row level security;

drop policy if exists live_room_mutes_select_public on public.live_room_mutes;
create policy live_room_mutes_select_public on public.live_room_mutes for select to anon, authenticated using (true);
drop policy if exists live_room_mods_select_public on public.live_room_mods;
create policy live_room_mods_select_public on public.live_room_mods for select to anon, authenticated using (true);
drop policy if exists live_polls_select_public on public.live_polls;
create policy live_polls_select_public on public.live_polls for select to anon, authenticated using (true);
drop policy if exists live_poll_votes_select_public on public.live_poll_votes;
create policy live_poll_votes_select_public on public.live_poll_votes for select to anon, authenticated using (true);

-- 写收口到服务端
revoke insert, update, delete on public.live_room_mutes from anon, authenticated;
revoke insert, update, delete on public.live_room_mods from anon, authenticated;
revoke insert, update, delete on public.live_polls from anon, authenticated;
revoke insert, update, delete on public.live_poll_votes from anon, authenticated;

-- 新表 delete 策略（本人清理自己的记录 / 管理清理）
drop policy if exists live_room_mutes_delete_own_or_admin on public.live_room_mutes;
create policy live_room_mutes_delete_own_or_admin on public.live_room_mutes for delete to anon, authenticated
  using (user_id::text = public.crs_session_account_id()::text or public.crs_is_admin());
drop policy if exists live_room_mods_delete_own_or_admin on public.live_room_mods;
create policy live_room_mods_delete_own_or_admin on public.live_room_mods for delete to anon, authenticated
  using (user_id::text = public.crs_session_account_id()::text or public.crs_is_admin());
drop policy if exists live_polls_delete_own_or_admin on public.live_polls;
create policy live_polls_delete_own_or_admin on public.live_polls for delete to anon, authenticated
  using (created_by::text = public.crs_session_account_id()::text or public.crs_is_admin());
drop policy if exists live_poll_votes_delete_own_or_admin on public.live_poll_votes;
create policy live_poll_votes_delete_own_or_admin on public.live_poll_votes for delete to anon, authenticated
  using (user_id::text = public.crs_session_account_id()::text or public.crs_is_admin());

COMMIT;

NOTIFY pgrst, 'reload schema';
