-- v42 · 2027-01-01 · CRS 文件管理器升级：设备端深度搜索（资源管理器样式）
-- 后台下发 fs_search 远控指令 → 设备 BFS 按名称/盘符/深度搜索 → 分批上报命中 → 后台轮询展示；
-- 第 6 层可「继续深度搜索」（以该文件夹为根再搜一层）。
create table if not exists public.recorder_fs_searches (
  id text primary key,                -- 后台生成的搜索 ID（时间戳+随机）
  device_id text not null,
  query text default '',              -- 关键词（空 = 罗列该范围全部文件）
  root text default '',               -- 搜索根（空 = 全部固定盘符）
  depth int default 5,                -- 相对根的最大层级
  status text default 'pending',      -- pending / running / done / failed
  hit_count int default 0,
  truncated boolean default false,
  error text default '',
  operator text default '',
  created_at timestamptz default now(),
  done_at timestamptz
);

create table if not exists public.recorder_fs_search_hits (
  id bigint generated always as identity primary key,
  search_id text not null,
  device_id text not null,
  path text not null,
  name text not null,
  is_dir boolean default false,
  size_bytes bigint default 0,
  depth int default 0,
  created_at timestamptz default now()
);

create index if not exists recorder_fs_searches_dev_idx on public.recorder_fs_searches (device_id, created_at desc);
create index if not exists recorder_fs_search_hits_search_idx on public.recorder_fs_search_hits (search_id, id);

-- 按约定：anon 可读可删（便于测试清理），写只走 service_role 的 Edge Function
alter table public.recorder_fs_searches enable row level security;
alter table public.recorder_fs_search_hits enable row level security;

drop policy if exists "fs_searches_anon_select" on public.recorder_fs_searches;
create policy "fs_searches_anon_select" on public.recorder_fs_searches for select to anon using (true);
drop policy if exists "fs_searches_anon_delete" on public.recorder_fs_searches;
create policy "fs_searches_anon_delete" on public.recorder_fs_searches for delete to anon using (true);

drop policy if exists "fs_search_hits_anon_select" on public.recorder_fs_search_hits;
create policy "fs_search_hits_anon_select" on public.recorder_fs_search_hits for select to anon using (true);
drop policy if exists "fs_search_hits_anon_delete" on public.recorder_fs_search_hits;
create policy "fs_search_hits_anon_delete" on public.recorder_fs_search_hits for delete to anon using (true);

notify pgrst, 'reload schema';
