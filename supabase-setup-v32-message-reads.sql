-- v32: 群聊/大厅精准已读回执与读者名单
create table if not exists public.group_reads (
  group_id uuid not null references public.groups(id) on delete cascade,
  message_id bigint not null references public.group_messages(id) on delete cascade,
  reader_id text not null,
  created_at timestamptz not null default now(),
  primary key (message_id, reader_id)
);
create index if not exists idx_group_reads_group_msg on public.group_reads (group_id, message_id);
alter table public.group_reads enable row level security;
grant select, insert, delete on public.group_reads to anon, authenticated;

drop policy if exists group_reads_select_all on public.group_reads;
drop policy if exists group_reads_insert_self on public.group_reads;
drop policy if exists group_reads_delete_self on public.group_reads;
create policy group_reads_select_all on public.group_reads for select to anon, authenticated using (true);
create policy group_reads_insert_self on public.group_reads for insert to anon, authenticated
  with check (reader_id = public.crs_session_account_id()::text
    or (reader_id like 'g-%' and public.crs_session_account_id() is null));
create policy group_reads_delete_self on public.group_reads for delete to anon, authenticated
  using (reader_id = public.crs_session_account_id()::text or reader_id like 'g-%');

-- 大厅已读：登录用户只能以自己的账号身份上报，游客只能用 g- 代码上报
drop policy if exists lobby_reads_insert on public.lobby_reads;
create policy lobby_reads_insert_self on public.lobby_reads for insert to anon, authenticated
  with check (reader_id = public.crs_session_account_id()::text
    or (reader_id like 'g-%' and public.crs_session_account_id() is null));
drop policy if exists lobby_reads_delete_self on public.lobby_reads;
create policy lobby_reads_delete_self on public.lobby_reads for delete to anon, authenticated
  using (reader_id = public.crs_session_account_id()::text or reader_id like 'g-%');
