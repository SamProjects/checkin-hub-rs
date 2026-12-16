// @name    smzdm_lottery
// @title   什么值得买-每日抽奖
// @cron    20 8 * * *
// @fields  SMZDM_COOKIE

import { SmzdmClient, getAccounts } from "./smzdm/client.js";

function parseJsonp(text) {
  const m = text.match(/(\{[\s\S]*\})/);
  return m ? JSON.parse(m[1]) : null;
}

export async function run(ctx) {
  const accounts = getAccounts(ctx);
  if (!accounts.length) {
    return { ok: false, summary: "缺少环境变量 SMZDM_COOKIE" };
  }

  const lines = [];
  for (const acc of accounts) {
    const bot = new SmzdmClient(ctx, acc.cookie, acc.sk);
    const ts = await bot.timestampSec();
    const params = {
      callback: `jQuery34100013381784658652585_${ts}`,
      active_id: "A6X1veWE2O",
      _: String(ts),
    };

    const chanceResp = await bot.getWeb(
      "https://zhiyou.smzdm.com/user/lottery/jsonp_get_current",
      params
    );
    const chance = parseJsonp(chanceResp.text);
    if (!chance || Number(chance.remain_free_lottery_count || 0) < 1) {
      lines.push(`账号#${acc.index}: 今日无免费抽奖机会`);
      continue;
    }

    const drawResp = await bot.getWeb(
      "https://zhiyou.smzdm.com/user/lottery/jsonp_draw",
      params
    );
    const draw = parseJsonp(drawResp.text);
    lines.push(`账号#${acc.index}: ${draw?.error_msg || "抽奖完成"}`);
  }

  return {
    ok: true,
    summary: `抽奖检查完成 (${accounts.length} 个账号)`,
    details: lines.join("\n"),
  };
}
