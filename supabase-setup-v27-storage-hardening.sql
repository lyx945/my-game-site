-- v27: 收紧 chat-files 存储桶匿名写/删权限（上传已改为 Edge 签发的签名 URL，读取保持公开）
-- 不新建表、不回收 storage.objects 全局表权限（不影响 app-downloads / notice-images / live-replays 等其他桶）。
drop policy if exists chat_files_insert on storage.objects;
drop policy if exists chat_files_delete on storage.objects;
