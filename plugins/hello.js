// @domains none
// @name    hello
// @title   示例插件 (QuickJS)
// @cron    0 8 * * *
// @fields  token

export async function run(ctx) {
  ctx.log.info("Hello from QuickJS plugin!");
  const token = ctx.account.token || "anonymous";
  const sig = ctx.crypto.md5(`hello:${token}`);

  const prevCount = Number(ctx.store.get("run_count") || "0");
  const nextCount = prevCount + 1;
  ctx.store.set("run_count", String(nextCount));

  await ctx.sleep(50);

  return {
    ok: true,
    summary: `示例签到成功 (第 ${nextCount} 次)`,
    details: `md5=${sig.slice(0, 12)}...`,
  };
}
