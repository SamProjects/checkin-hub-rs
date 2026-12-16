// @name    smzdm_checkin
// @title   什么值得买-每日签到
// @cron    10 8 * * *
// @fields  SMZDM_COOKIE, SMZDM_SK

import { SmzdmClient, getAccounts } from "./smzdm/client.js";

export async function run(ctx) {
  const accounts = getAccounts(ctx);
  if (!accounts.length) {
    return { ok: false, summary: "缺少环境变量 SMZDM_COOKIE (或 ANDROID_COOKIE)" };
  }

  const lines = [];
  let okCount = 0;

  for (const acc of accounts) {
    const bot = new SmzdmClient(ctx, acc.cookie, acc.sk);
    const resp = await bot.postApp("https://user-api.smzdm.com/checkin");
    if (!resp.ok) {
      lines.push(`账号#${acc.index}: HTTP ${resp.status}`);
      continue;
    }
    const json = resp.json();
    if (Number(json.error_code) !== 0) {
      lines.push(`账号#${acc.index}: ${json.error_msg || "签到失败"}`);
      continue;
    }

    okCount++;
    const d = json.data || {};
    let line = `账号#${acc.index}: 连续签到 ${d.daily_num ?? "-"} 天 | 金币 ${d.cgold ?? "-"} | 积分 ${d.cpoints ?? "-"} | 经验 ${d.cexperience ?? "-"} | 等级 ${d.rank ?? "-"} | 补签卡 ${d.cards ?? "-"}`;

    // 查询值会员信息
    try {
      const vipResp = await bot.postApp("https://user-api.smzdm.com/vip");
      if (vipResp.ok) {
        const vj = vipResp.json();
        if (Number(vj.error_code) === 0 && vj.data?.vip) {
          const v = vj.data.vip;
          line += ` | 值会员 Lv.${v.exp_level} (${v.exp_current_level})`;
        }
      }
    } catch (_) {}

    lines.push(line);
  }

  return {
    ok: okCount === accounts.length,
    summary: `签到完成 (${okCount}/${accounts.length})`,
    details: lines.join("\n"),
  };
}
