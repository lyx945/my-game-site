-- v36 · 直播清晰度新增「原画」顶档（source = 屏幕/设备原生分辨率，一般高于 1080P）
-- 仅放宽 live_rooms.quality 约束取值，不新建表；原有 RLS 不变。

BEGIN;

ALTER TABLE public.live_rooms
  DROP CONSTRAINT IF EXISTS live_rooms_quality_check;
ALTER TABLE public.live_rooms
  ADD CONSTRAINT live_rooms_quality_check
  CHECK (quality IN ('source', '1080', '720', '540', '360'));

COMMIT;

NOTIFY pgrst, 'reload schema';
