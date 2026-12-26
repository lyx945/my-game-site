-- v31: 中转额度对齐上游 HF×Cloudflare 免费 10GB/月
update public.app_config set value = '10', updated_at = now() where key = 'RELAY_MONTHLY_LIMIT_GB';
insert into public.app_config (key, value) values ('RELAY_MONTHLY_LIMIT_GB', '10')
  on conflict (key) do nothing;

create or replace function public.relay_quota()
returns json
language sql
stable
security definer
set search_path = public
as $$
  with used as (
    select coalesce(sum(bytes), 0) as b from public.relay_usage where month = to_char(now(), 'YYYY-MM')
  ), lim as (
    select coalesce((select value::bigint from public.app_config where key = 'RELAY_MONTHLY_LIMIT_GB'), 10) as gb
  )
  select json_build_object(
    'used', (select b from used),
    'limit_bytes', (select gb from lim) * 1024::bigint * 1024 * 1024,
    'limit_gb', (select gb from lim),
    'blocked', (select b from used) >= (select gb from lim) * 1024::bigint * 1024 * 1024
  );
$$;
revoke all on function public.relay_quota() from public, anon, authenticated;
grant execute on function public.relay_quota() to service_role;
notify pgrst, 'reload schema';
