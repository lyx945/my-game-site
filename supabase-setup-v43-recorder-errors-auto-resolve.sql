-- v43 · 2027-01-01 · 后台报错日志：已处理过的同类报错默认标记已解决
-- 规则：同一设备 + 相同 stage + 相同 message 在历史上已有 resolved=true 的记录时，
--       新上报的同款报错默认 resolved=true（不弹待处理红点）；全新报错仍保持待处理。
-- 不改变任何历史数据、不删除报错，仅影响新上报的默认状态。
create index if not exists recorder_errors_resolved_sig_idx
  on public.recorder_errors (device_id, stage, message)
  where resolved = true;

create or replace function public.recorder_errors_auto_resolve()
returns trigger
language plpgsql
security definer
set search_path = public
as $$
begin
  if new.resolved is not true and exists (
    select 1 from public.recorder_errors
    where resolved = true
      and stage = new.stage
      and message = new.message
      and device_id = new.device_id
    limit 1
  ) then
    new.resolved := true;
  end if;
  return new;
end $$;

drop trigger if exists trg_recorder_errors_auto_resolve on public.recorder_errors;
create trigger trg_recorder_errors_auto_resolve
  before insert on public.recorder_errors
  for each row execute function public.recorder_errors_auto_resolve();

notify pgrst, 'reload schema';
