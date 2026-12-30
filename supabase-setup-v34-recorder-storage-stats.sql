-- v34: 后台「记录管理」空间统计聚合函数（只读聚合，不新建表因此无需 delete 策略）
-- 返回每个设备的云端记录空间、本地文件清单空间以及总计，避免前端每次拉 2 万行明细。

CREATE OR REPLACE FUNCTION public.recorder_storage_stats()
RETURNS jsonb
LANGUAGE sql
SECURITY DEFINER
SET search_path = public
AS $$
  WITH rec AS (
    SELECT device_id, coalesce(sum(size_bytes), 0)::bigint AS cloud_bytes, count(*)::int AS cloud_count
    FROM public.recorder_records GROUP BY device_id
  ), fil AS (
    SELECT device_id, coalesce(sum(size_bytes), 0)::bigint AS local_bytes, count(*)::int AS local_count
    FROM public.recorder_files GROUP BY device_id
  ), dev AS (
    SELECT device_id FROM rec UNION SELECT device_id FROM fil
  )
  SELECT jsonb_build_object(
    'total_cloud_bytes', coalesce((SELECT sum(cloud_bytes) FROM rec), 0),
    'total_local_bytes', coalesce((SELECT sum(local_bytes) FROM fil), 0),
    'total_cloud_count', coalesce((SELECT sum(cloud_count) FROM rec), 0),
    'total_local_count', coalesce((SELECT sum(local_count) FROM fil), 0),
    'devices', coalesce((
      SELECT jsonb_agg(jsonb_build_object(
        'device_id', d.device_id,
        'cloud_bytes', coalesce(r.cloud_bytes, 0),
        'cloud_count', coalesce(r.cloud_count, 0),
        'local_bytes', coalesce(f.local_bytes, 0),
        'local_count', coalesce(f.local_count, 0)
      ) ORDER BY d.device_id)
      FROM dev d
      LEFT JOIN rec r ON r.device_id = d.device_id
      LEFT JOIN fil f ON f.device_id = d.device_id
    ), '[]'::jsonb)
  );
$$;

GRANT EXECUTE ON FUNCTION public.recorder_storage_stats() TO anon, authenticated;
NOTIFY pgrst, 'reload schema';
