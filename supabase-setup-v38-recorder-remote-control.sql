-- v38：CRS 基础远控（指令队列 + 远程协助截屏存档），配合 CRS v1.2.0 / 后台远程协助与文件管理增强
-- 指令由后台 admin-write 写入，设备端 0.7s 轮询执行并经 recorder-upload rc_ack 回执；全员（anon）只读用于后台展示与设备轮询
BEGIN;

CREATE TABLE IF NOT EXISTS public.recorder_rc_commands (
  id bigserial PRIMARY KEY,
  device_id text NOT NULL,
  kind text NOT NULL,
  payload jsonb NOT NULL DEFAULT '{}'::jsonb,
  status text NOT NULL DEFAULT 'pending',
  result jsonb NOT NULL DEFAULT '{}'::jsonb,
  operator text NOT NULL DEFAULT '',
  created_at timestamptz NOT NULL DEFAULT now(),
  done_at timestamptz
);

CREATE INDEX IF NOT EXISTS recorder_rc_commands_dev_idx
  ON public.recorder_rc_commands (device_id, status, id);
CREATE INDEX IF NOT EXISTS recorder_rc_commands_created_idx
  ON public.recorder_rc_commands (created_at DESC);

CREATE TABLE IF NOT EXISTS public.recorder_rc_shots (
  id bigserial PRIMARY KEY,
  device_id text NOT NULL,
  command_id bigint,
  storage_path text NOT NULL DEFAULT '',
  size_bytes bigint NOT NULL DEFAULT 0,
  created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS recorder_rc_shots_dev_idx
  ON public.recorder_rc_shots (device_id, created_at DESC);

ALTER TABLE public.recorder_rc_commands ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.recorder_rc_shots ENABLE ROW LEVEL SECURITY;

-- 只读策略（后台展示远控日志 / 设备轮询待执行指令）；写入仅通过 service_role 的 Edge Function
DROP POLICY IF EXISTS "anon select recorder_rc_commands" ON public.recorder_rc_commands;
CREATE POLICY "anon select recorder_rc_commands" ON public.recorder_rc_commands
  FOR SELECT TO anon USING (true);

-- 每个新表都必须带 anon delete 策略，便于清理测试数据（2026-11-19 约定）
DROP POLICY IF EXISTS "anon delete recorder_rc_commands" ON public.recorder_rc_commands;
CREATE POLICY "anon delete recorder_rc_commands" ON public.recorder_rc_commands
  FOR DELETE TO anon USING (true);

DROP POLICY IF EXISTS "anon select recorder_rc_shots" ON public.recorder_rc_shots;
CREATE POLICY "anon select recorder_rc_shots" ON public.recorder_rc_shots
  FOR SELECT TO anon USING (true);

DROP POLICY IF EXISTS "anon delete recorder_rc_shots" ON public.recorder_rc_shots;
CREATE POLICY "anon delete recorder_rc_shots" ON public.recorder_rc_shots
  FOR DELETE TO anon USING (true);

GRANT SELECT, DELETE ON public.recorder_rc_commands TO anon, authenticated;
GRANT SELECT, DELETE ON public.recorder_rc_shots TO anon, authenticated;

COMMIT;

NOTIFY pgrst, 'reload schema';
