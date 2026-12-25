
create or replace function public.chat_ai_usage_stats() returns jsonb
language sql stable security definer set search_path = public
as $$
  select jsonb_build_object(
    'totalCalls', count(*),
    'totalTokens', coalesce(sum(total_tokens),0),
    'todayCalls', count(*) filter (where created_at >= date_trunc('day', now())),
    'todayTokens', coalesce(sum(total_tokens) filter (where created_at >= date_trunc('day', now())),0),
    'flashTokens', coalesce(sum(total_tokens) filter (where model_id = 'deepseek-flash'),0),
    'proTokens', coalesce(sum(total_tokens) filter (where model_id = 'deepseek-v4-pro'),0),
    'avgTokens', case when count(*) > 0 then round(coalesce(sum(total_tokens),0)::numeric / count(*)) else 0 end
  ) from public.ai_usage_log;
$$;
revoke all on function public.chat_ai_usage_stats() from public, anon, authenticated;
grant execute on function public.chat_ai_usage_stats() to service_role;
notify pgrst, 'reload schema';
