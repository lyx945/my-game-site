// Supabase Edge Function: ai-file
// 登录用户上传文档到 DeepSeek Files API，返回 file_id 供 ai-chat 在对话中引用。
// 密钥仅存在于服务端；purpose 必须先于 file 字段追加（官方硬性要求）。
import "jsr:@supabase/functions-js/edge-runtime.d.ts";
import { createClient } from "https://esm.sh/@supabase/supabase-js@2";

const CORS = {
  "Access-Control-Allow-Origin": "*",
  "Access-Control-Allow-Methods": "POST, OPTIONS",
  "Access-Control-Allow-Headers": "authorization, apikey, content-type, x-client-info, x-crs-session, x-session-token",
};

const AI_KEY = "__DEEPSEEK_KEY__"; // 部署时由脚本从线上已部署函数注入，绝不写入仓库与日志
const MAX_UPLOAD = 20 * 1024 * 1024; // 20 MB（官方上限 100 MiB，此处控制浏览器等待时间）
const PLAIN_EXTS = new Set([
  "txt", "md", "markdown", "csv", "json", "xlsx", "xls", "epub", "mobi",
  "py", "js", "ts", "tsx", "jsx", "html", "css", "java", "c", "cpp", "h", "go", "rs", "sql", "log", "xml", "yaml", "yml",
]);

const admin = createClient(
  Deno.env.get("SUPABASE_URL")!,
  Deno.env.get("SUPABASE_SERVICE_ROLE_KEY")!
);

async function verifySession(req: Request): Promise<string | null> {
  const tok = (req.headers.get("x-crs-session") || req.headers.get("x-session-token") || "").trim();
  if (!tok) return null;
  try {
    const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(tok));
    const hash = Array.from(new Uint8Array(digest)).map((b) => b.toString(16).padStart(2, "0")).join("");
    const { data } = await admin.from("auth_sessions")
      .select("account_id")
      .eq("token_hash", hash)
      .is("revoked_at", null)
      .gt("expires_at", new Date().toISOString())
      .maybeSingle();
    return data?.account_id || null;
  } catch { return null; }
}

Deno.serve(async (req: Request) => {
  if (req.method === "OPTIONS") return new Response("ok", { headers: CORS });

  const accId = await verifySession(req);
  if (!accId) return json({ error: "请先登录后再上传文件给 AI" }, 401);

  let form: FormData;
  try { form = await req.formData(); }
  catch { return json({ error: "请求格式错误，需以 multipart/form-data 上传" }, 400); }

  const file = form.get("file");
  if (!(file instanceof File)) return json({ error: "请选择要上传的文件" }, 400);
  if (file.size <= 0) return json({ error: "文件为空" }, 400);
  if (file.size > MAX_UPLOAD) return json({ error: "文件不能超过 20 MB" }, 413);

  const ext = String(file.name || "").split(".").pop()?.toLowerCase() || "";
  const requested = String(form.get("purpose") || "");
  const allowed = ["text_recognition", "rich_layout_recognition", "user_data"];
  const purpose = allowed.includes(requested)
    ? requested
    : (PLAIN_EXTS.has(ext) ? "user_data" : "text_recognition");

  // purpose 必须在 file 之前
  const fd = new FormData();
  fd.append("purpose", purpose);
  fd.append("file", file, file.name || "document");

  try {
    const resp = await fetch("https://api.deepseek.com/files", {
      method: "POST",
      headers: { Authorization: "Bearer " + AI_KEY },
      body: fd,
      signal: AbortSignal.timeout(120000),
    });
    const data = await resp.json();
    if (!resp.ok) {
      console.error("[ai-file] DeepSeek error", resp.status, JSON.stringify(data).slice(0, 300));
      return json({ error: "文件解析失败，请检查格式或稍后重试" }, 502);
    }
    return json({
      ok: true,
      file_id: data?.id || "",
      filename: data?.filename || file.name,
      bytes: data?.bytes || file.size,
      purpose,
    });
  } catch (e) {
    console.error("[ai-file] upload failed", e);
    return json({ error: "文件上传超时或网络异常，请稍后重试" }, 502);
  }
});

function json(obj: unknown, status = 200) {
  return new Response(JSON.stringify(obj), { status, headers: { ...CORS, "Content-Type": "application/json" } });
}
