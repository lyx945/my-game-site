-- v41 · 2027-01-01 · CRS 删除占位（tombstone）
-- 背景：「疑似无用内容」清理与云端文件删除后，保留记录行作为占位（证明这里曾有过内容），
--       预览时展示占位卡而不是直接消失；deleted_at 非空即代表云端文件已被删除。
alter table public.recorder_records add column if not exists deleted_at timestamptz;

-- 存量扫描状态：true 表示该记录已被后台扫描核对过（无论是否标记），
-- 扫描列表只返回 suspect_checked=false 的记录，避免反复重扫。
alter table public.recorder_records add column if not exists suspect_checked boolean default false;

-- 部分索引：后台按设备查「已删除占位」记录
create index if not exists recorder_records_deleted_idx
  on public.recorder_records (device_id, recorded_at desc)
  where deleted_at is not null;

notify pgrst, 'reload schema';
