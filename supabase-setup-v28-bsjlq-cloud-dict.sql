-- v28: 背诵记录器账号云字典（2026-12-25，仅本地存档，本轮未执行、未上传）
-- 用途：把原 CoCo 作品 cloudDictId=36646 的按 key 存/取映射为本站账号隔离的云端 KV
-- 调用方：auth-bridge Edge Function 的 bsjlq_dict_get / bsjlq_dict_set（service_role 读写，鉴权走 x-session-token）

create table if not exists public.bsjlq_cloud_dict (
  account_id uuid not null references public.accounts(id) on delete cascade,
  dict_key text not null,
  dict_value text not null default '',
  updated_at timestamptz not null default now(),
  primary key (account_id, dict_key)
);

alter table public.bsjlq_cloud_dict enable row level security;

-- 所有客户端读写统一经 auth-bridge 校验会话后由 service_role 执行；
-- 客户端不直接访问本表，保留一条恒假的 anon delete 策略满足建表规范且不放行匿名删除。
drop policy if exists bsjlq_cloud_dict_anon_deny_delete on public.bsjlq_cloud_dict;
create policy bsjlq_cloud_dict_anon_deny_delete on public.bsjlq_cloud_dict
  for delete to anon using (false);

notify pgrst, 'reload schema';
