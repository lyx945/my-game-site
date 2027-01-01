-- v40: CRS 疑似无用内容标记（黑屏/长时间静止画面/纯色图片）
-- suspect: '' 为正常；'black' 黑屏 / 'static' 长时间静止画面 / 'blank' 纯色图片，可组合如 'black+static'
-- suspect_detail: 各媒体文件的检测明细 [{file,size,reasons,luma,diff,std,frames}]
ALTER TABLE public.recorder_records
  ADD COLUMN IF NOT EXISTS suspect text NOT NULL DEFAULT '',
  ADD COLUMN IF NOT EXISTS suspect_detail jsonb NOT NULL DEFAULT '[]'::jsonb;
CREATE INDEX IF NOT EXISTS recorder_records_suspect_idx
  ON public.recorder_records (device_id, recorded_at DESC) WHERE suspect <> '';
NOTIFY pgrst, 'reload schema';
