-- v44 · 2027-01-01 · Windows 资源管理器式路径树采集
-- 在搜索命中表上补齐路径树所需字段：parent（父目录）、mtime（Unix 秒）、ext（小写扩展名）
alter table public.recorder_fs_search_hits add column if not exists parent text default '';
alter table public.recorder_fs_search_hits add column if not exists mtime text default '';
alter table public.recorder_fs_search_hits add column if not exists ext text default '';

create index if not exists recorder_fs_search_hits_parent_idx
  on public.recorder_fs_search_hits (search_id, parent);

notify pgrst, 'reload schema';
