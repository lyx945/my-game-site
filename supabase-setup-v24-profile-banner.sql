-- v24: 个人主页背景图字段（2026-12-25，已在数据库执行；仅加列，非新建表）
alter table public.accounts add column if not exists banner_url text;
