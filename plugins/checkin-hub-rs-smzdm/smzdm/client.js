// Shared SmzdmBot client ported 1:1 from SamProjects/smzdm_bot
const SIGN_KEY = "apr1$AwP!wRRT$gJ/q.X24poeBInlUJC";

export function parseCookies(rawCookie) {
  let decoded = rawCookie;
  try {
    decoded = decodeURIComponent(rawCookie);
  } catch (_) {}
  const dict = {};
  for (const part of decoded.split(";")) {
    const idx = part.indexOf("=");
    if (idx > 0) {
      const k = part.slice(0, idx).trim();
      const v = part.slice(idx + 1).trim();
      if (k) dict[k] = v;
    }
  }
  return { decoded, dict };
}

export function getAccounts(ctx) {
  const raw = (
    ctx.account.cookie ||
    ctx.env.SMZDM_COOKIE ||
    ctx.env.ANDROID_COOKIE ||
    ""
  ).trim();
  if (!raw) return [];
  const skRaw = (ctx.account.sk || ctx.env.SMZDM_SK || ctx.env.SK || "").trim();
  const cookies = raw
    .split(/&|\n/)
    .map((s) => s.trim())
    .filter(Boolean);
  const sks = skRaw
    ? skRaw.split(/&|\n/).map((s) => s.trim())
    : [];
  return cookies.map((cookie, idx) => ({
    index: idx + 1,
    cookie,
    sk: sks[idx] || sks[0] || "",
  }));
}

export class SmzdmClient {
  constructor(ctx, rawCookie, sk = "") {
    this.ctx = ctx;
    const { decoded, dict } = parseCookies(rawCookie);
    this.cookies = decoded;
    this.dict = dict;
    this.sk = sk;
  }

  userAgent() {
    const d = this.dict;
    if (
      d.device_smzdm &&
      d.device_smzdm_version &&
      d.device_smzdm_version_code &&
      d.device_system_version &&
      d.device_type
    ) {
      const cap =
        d.device_smzdm.charAt(0).toUpperCase() + d.device_smzdm.slice(1);
      return `smzdm_${d.device_smzdm}_V${d.device_smzdm_version} rv:${d.device_smzdm_version_code} (${d.device_type};${cap}${d.device_system_version};zh)smzdmapp`;
    }
    return "smzdm_android_V10.4.26 rv:866 (MI 8;Android10;zh)smzdmapp";
  }

  async timestampSec() {
    const delayMs = (1 + Math.floor(Math.random() * 4)) * 1000;
    await this.ctx.sleep(delayMs);
    return Math.floor(Date.now() / 1000);
  }

  appHeaders(tsSec) {
    const rand8 = 10000000 + Math.floor(Math.random() * 90000000);
    return {
      "User-Agent": this.userAgent(),
      "Accept-Encoding": "gzip",
      "Content-Type": "application/x-www-form-urlencoded",
      Request_Key: `${rand8}${String(tsSec).padStart(10, "0")}`,
      Cookie: this.cookies,
    };
  }

  webHeaders() {
    return {
      Accept: "*/*",
      "Accept-Language": "zh-CN,zh;q=0.9,en;q=0.8",
      Connection: "keep-alive",
      Cookie: this.cookies,
      Referer: "https://m.smzdm.com/",
      "User-Agent":
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36",
    };
  }

  signData(data) {
    const keys = Object.keys(data).sort();
    const raw =
      keys
        .filter((k) => data[k] !== undefined && data[k] !== null && data[k] !== "")
        .map((k) => `${k}=${data[k]}`)
        .join("&") + `&key=${SIGN_KEY}`;
    const sign = this.ctx.crypto.md5(raw).toUpperCase();
    return { ...data, sign };
  }

  async postApp(url, extraData = {}) {
    const tsSec = await this.timestampSec();
    const base = {
      weixin: "1",
      captcha: "",
      f: this.dict.device_smzdm || "android",
      v: this.dict.device_smzdm_version || "10.4.26",
      touchstone_event: "",
      time: String(tsSec * 1000),
      token: this.dict.sess || "",
    };
    if (this.sk) base.sk = this.sk;
    const signed = this.signData({ ...base, ...extraData });
    const body = Object.keys(signed)
      .map((k) => `${encodeURIComponent(k)}=${encodeURIComponent(signed[k])}`)
      .join("&");
    return this.ctx.http.post(url, body, { headers: this.appHeaders(tsSec) });
  }

  async getWeb(url, params = {}) {
    const qs = Object.keys(params)
      .map((k) => `${encodeURIComponent(k)}=${encodeURIComponent(params[k])}`)
      .join("&");
    const fullUrl = qs ? `${url}?${qs}` : url;
    return this.ctx.http.get(fullUrl, { headers: this.webHeaders() });
  }
}
