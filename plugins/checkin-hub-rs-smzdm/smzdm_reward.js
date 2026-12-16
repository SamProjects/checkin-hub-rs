// @name    smzdm_reward
// @title   什么值得买-每日奖励与连签奖励
// @cron    25 14 * * *
// @fields  SMZDM_COOKIE, SMZDM_SK

import { SmzdmClient, getAccounts } from "./smzdm/client.js";

export async function run(ctx) {
  const accounts = getAccounts(ctx);
  if (!accounts.length) {
    return { ok: false, summary: "缺少环境变量 SMZDM_COOKIE" };
  }

  const lines = [];
  for (const acc of accounts) {
    const bot = new SmzdmClient(ctx, acc.cookie, acc.sk);
    const parts = [];

    // 1. 每日全部奖励 (all_reward)
    const r1 = await bot.postApp("https://user-api.smzdm.com/checkin/all_reward");
    if (r1.ok) {
      const j1 = r1.json();
      if (Number(j1.error_code) === 0 && j1.data?.normal_reward?.gift) {
        const g = j1.data.normal_reward.gift;
        const msg = g.title
          ? `${g.title}: ${g.content_str}`
          : `${g.content_str || ""}: ${g.sub_content || ""}`;
        if (msg.trim()) parts.push(msg.trim());
      }
    }

    // 2. 检查连续签到额外奖励 (show_view_v2 -> extra_reward)
    const r2 = await bot.postApp("https://user-api.smzdm.com/checkin/show_view_v2");
    if (r2.ok) {
      const j2 = r2.json();
      const rows = j2.data?.rows || [];
      const card = rows.find((item) => String(item.cell_type) === "18001");
      const canClaim = card?.cell_data?.checkin_continue?.continue_checkin_reward_show;
      if (canClaim) {
        const r3 = await bot.postApp("https://user-api.smzdm.com/checkin/extra_reward");
        if (r3.ok) {
          const j3 = r3.json();
          parts.push(`连签额外奖励: ${j3.data?.title || j3.error_msg || "已领取"}`);
        }
      }
    }

    lines.push(`账号#${acc.index}: ${parts.length ? parts.join(" | ") : "今日暂无可领奖励"}`);
  }

  return {
    ok: true,
    summary: `奖励检查完成 (${accounts.length} 个账号)`,
    details: lines.join("\n"),
  };
}
