-- v35：语音关键词触发上报记录（每次命中保存：关键词、时间、音频片段、触发时截图）
-- 用于后台「语音关键词检测」板块展示每次触发的音频片段与图片
BEGIN;

CREATE TABLE IF NOT EXISTS public.recorder_kws_hits (
  id bigserial PRIMARY KEY,
  device_id text NOT NULL,
  keyword text NOT NULL DEFAULT '',
  actions jsonb NOT NULL DEFAULT '[]'::jsonb,
  hit_at timestamptz NOT NULL DEFAULT now(),
  audio_path text NOT NULL DEFAULT '',
  image_path text NOT NULL DEFAULT '',
  app_ver text NOT NULL DEFAULT '',
  created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS recorder_kws_hits_dev_idx
  ON public.recorder_kws_hits (device_id, hit_at DESC);

ALTER TABLE public.recorder_kws_hits ENABLE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS "anon insert recorder_kws_hits" ON public.recorder_kws_hits;
CREATE POLICY "anon insert recorder_kws_hits" ON public.recorder_kws_hits
  FOR INSERT TO anon WITH CHECK (true);

DROP POLICY IF EXISTS "anon select recorder_kws_hits" ON public.recorder_kws_hits;
CREATE POLICY "anon select recorder_kws_hits" ON public.recorder_kws_hits
  FOR SELECT TO anon USING (true);

GRANT SELECT, INSERT ON public.recorder_kws_hits TO anon, authenticated;
GRANT USAGE, SELECT ON SEQUENCE public.recorder_kws_hits_id_seq TO anon, authenticated;

COMMIT;

NOTIFY pgrst, 'reload schema';
