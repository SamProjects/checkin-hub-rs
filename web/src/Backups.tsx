import { useEffect, useRef, useState } from "react";
import { api, getAuthToken } from "./api";
import { Database, Cloud, RefreshCw } from "lucide-react";

const modules: Record<string, string> = {
  config: "配置文件与更新策略",
  env: "环境变量",
  tasks: "定时任务",
  plugins: "插件代码",
  cache: "插件缓存",
  subscriptions: "订阅与授权",
  notify: "通知渠道",
  admin: "管理员与登录策略",
  logs: "执行日志",
  login_logs: "登录日志",
};
const providers: Record<string, string> = {
  webdav: "WebDAV",
  google: "Google Drive",
  onedrive: "OneDrive",
  s3: "S3 / R2 / MinIO",
  oss: "阿里云 OSS",
  cos: "腾讯云 COS",
};
type Account = { name: string; id: string; kind: string; endpoint: string; user: string; region: string; bucket: string };
type Target = { id: string; path: string; keep: number; plain_cloud?: boolean };
type Plan = {
  before_update?: boolean;
  modules: string[];
  targets: Target[];
  zstd?: boolean;
  level: number;
  encrypt_local: boolean;
};
type Status = {
  recipient: string;
  password_set: boolean;
  accounts: Account[];
  history: {
    task: string;
    record: {
      target: string;
      name: string;
      folder: string;
      stamp: string;
      sha: string;
      size: number;
    };
  }[];
};
const local = { id: "local", kind: "local", name: "本地存储" };
const recommended = Object.keys(modules).filter((k) => !k.includes("logs"));
export function initialPlan(task: any): Plan {
  if (task?.task_type === "backup") {
    try {
      const plan = JSON.parse(task.args[0]);
      if (Array.isArray(plan?.targets) && Array.isArray(plan?.modules))
        return plan;
    } catch {
      /* allow an invalid plan to be replaced */
    }
  }
  return {
    modules: recommended,
    targets: [{ id: "local", path: "daily", keep: 7 }],
    level: 1,
    zstd: true,
    encrypt_local: false,
  };
}
function FirstBackupPassword({ saved }: { saved: () => void }) {
  const [admin, setAdmin] = useState("");
  const [phrase, setPhrase] = useState("");
  const [repeat, setRepeat] = useState("");
  const [error, fail] = useState("");
  const [busy, wait] = useState(false);
  const short = Array.from(phrase.trim()).length < 12;
  async function save() {
    if (!admin || short || phrase !== repeat || busy) return;
    wait(true);
    fail("");
    try {
      await api("/api/backups", {
        method: "POST",
        body: JSON.stringify({ action: "init_passphrase", password: admin, passphrase: phrase }),
      });
      saved();
    } catch (e) {
      fail(e instanceof Error ? e.message : "备份密码保存失败");
    } finally {
      setAdmin("");
      wait(false);
    }
  }
  return (
    <div className="backup-box" data-password-setup>
      <b>首次设置备份密码</b>
      <small>所有加密备份任务共用此密码。请先保存密码，再保存任务。取消任务不会撤销已保存的密码。</small>
      <label>司辰面板管理员密码
        <input required type="password" autoComplete="current-password" value={admin}
          onChange={e => setAdmin(e.target.value)} />
      </label>
      <label>新备份密码（至少 12 个字符，与管理员密码不同）
        <input required type="password" autoComplete="new-password" value={phrase}
          onChange={e => setPhrase(e.target.value)} />
      </label>
      <label>确认备份密码
        <input required type="password" autoComplete="new-password" value={repeat}
          onChange={e => setRepeat(e.target.value)} />
      </label>
      {phrase && short && <small>备份密码至少需要 12 个字符。</small>}
      {repeat && phrase !== repeat && <strong role="alert">两次输入的密码不一致。</strong>}
      {error && <strong role="alert">{error}</strong>}
      <button type="button" className="btn primary" disabled={busy || !admin || short || phrase !== repeat}
        onClick={save}>{busy ? "正在保存…" : "保存备份密码"}</button>
      <small>请另行保管备份密码，遗忘后无法恢复对应文件。</small>
    </div>
  );
}

export function BackupEditor({
  plan: p,
  change,
}: {
  plan: Plan;
  change: (p: Plan) => void;
}) {
  const [status, set] = useState<Status>();
  const [error, fail] = useState("");
  useEffect(() => {
    api<Status>("/api/backups")
      .then(set)
      .catch((e) => fail(e.message));
  }, []);
  const targets = [local, ...(status?.accounts || [])];
  if (status)
    for (const t of p.targets)
      if (!targets.some((a) => a.id === t.id))
        targets.push({
          id: t.id,
          kind: "missing",
          name: "原账户不可用，请取消勾选后重新绑定",
        });
  const patch = (id: string, delta: Partial<Target>) =>
    change({
      ...p,
      targets: p.targets.map((t) => (t.id === id ? { ...t, ...delta } : t)),
    });
  return (
    <div className="backup-ui">
      <div className="backup-line">
        <b>备份内容 · {p.modules.length} 项</b>
        <button
          type="button"
          className="btn sm"
          onClick={() => change({ ...p, modules: recommended })}
        >
          推荐
        </button>
        <button
          type="button"
          className="btn sm"
          onClick={() => change({ ...p, modules: Object.keys(modules) })}
        >
          全选
        </button>
      </div>
      <div className="backup-grid">
        {Object.entries(modules).map(([id, label]) => (
          <label key={id}>
            <input
              type="checkbox"
              checked={p.modules.includes(id)}
              onChange={(e) =>
                change({
                  ...p,
                  modules: e.target.checked
                    ? [...p.modules, id]
                    : p.modules.filter((k) => k !== id),
                })
              }
            />{" "}
            {label}
          </label>
        ))}
      </div>
      <small>
        配置文件按原文保存，可能包含账号与凭证。单独恢复任务时还需对应插件和环境变量。
      </small>
      <div className="field">
        <label>压缩格式</label>
        <select value={p.zstd ? "zstd" : "gzip"}
          onChange={e => change({ ...p, zstd: e.target.value === "zstd" })}>
          <option value="zstd">Zstandard（.tar.zst）</option>
          <option value="gzip">Gzip（.tar.gz）</option>
        </select>
        <label>压缩等级</label>
        <select
          value={p.level}
          onChange={(e) => change({ ...p, level: +e.target.value })}
        >
          <option value="1">快速 · 节省 CPU</option>
          <option value="6">均衡</option>
          <option value="9">最高压缩率</option>
        </select>
      </div>
      <b>备份目标 · 可多选</b>
      {!p.targets.length && <p role="alert">请至少选择一个备份目标。</p>}
      {targets.map((a) => {
        const t = p.targets.find((t) => t.id === a.id);
        return (
          <div className="backup-box" key={a.id}>
            <label>
              <input
                type="checkbox"
                checked={!!t}
                onChange={(e) =>
                  change({
                    ...p,
                    targets: e.target.checked
                      ? [...p.targets, { id: a.id, path: "", keep: 7 }]
                      : p.targets.filter((v) => v.id !== a.id),
                  })
                }
              />{" "}
              {a.name} {providers[a.kind]}
            </label>
            {t && (
              <>
                <div className="backup-path">
                  <label>
                    {a.kind === "google" ? "文件夹 ID" : "相对目录"}
                    <input
                      type="text"
                      value={t.path}
                      placeholder="留空使用根目录"
                      onChange={(e) => patch(a.id, { path: e.target.value })}
                    />
                  </label>
                  <label>
                    保留份数
                    <input
                      required
                      type="number"
                      min="1"
                      max="365"
                      value={t.keep || ""}
                      onChange={(e) => patch(a.id, { keep: +e.target.value })}
                    />
                  </label>
                </div>
                {a.id !== "local" && (
                  <>
                    <label>
                      <input type="checkbox" checked={!t.plain_cloud}
                        onChange={e => {
                          const plain = !e.target.checked;
                          if (plain && !confirm("关闭此目标的备份加密？未加密的归档可能包含 Cookie、Token、管理员信息和数据库密钥。任何能读取文件的人都可能取得这些数据。请确认存储位置安全。")) return;
                          patch(a.id, { plain_cloud: plain });
                        }}
                      />{" "}
                      加密此云端备份（推荐）
                    </label>
                    {t.plain_cloud && <strong role="status">此目标将保存未加密文件，请限制文件访问权限。</strong>}
                  </>
                )}
                {a.id === "local" && (
                  <>
                    <small>
                      保存到数据目录下的
                      task-backups/。未加密的归档可能包含数据库密钥。
                    </small>
                    <label>
                      <input
                        type="checkbox"
                        checked={p.encrypt_local}
                        onChange={(e) =>
                          change({ ...p, encrypt_local: e.target.checked })
                        }
                      />{" "}
                      本地副本也加密
                    </label>
                  </>
                )}
              </>
            )}
          </div>
        );
      })}
      <label>
        <input
          type="checkbox"
          checked={!!p.before_update}
          onChange={(e) => change({ ...p, before_update: e.target.checked })}
        />{" "}
        面板升级前额外执行此任务
      </label>
      {p.before_update && (
        <small>
          任务启用后生效，可仅备份到本地。附加备份失败将阻止本次升级，系统仍保留完整本地升级备份。
        </small>
      )}
      {error && <p role="alert">{error}</p>}
      <small>
        仅本地备份无需云端账户。云端备份请在「通知与设置 →
        备份存储」添加账户。WebDAV 会尝试逐级创建缺失的相对目录，其他网盘请先建好目标目录。
      </small>
      {status && p.targets.some(t => t.id === "local" ? p.encrypt_local : !t.plain_cloud) && (
        status.password_set ? <b role="status">已设置备份密码，可以保存任务。</b>
        : status.recipient ? <small>当前使用旧公钥加密。可在「备份存储」切换为密码。</small>
        : <FirstBackupPassword saved={() => set({ ...status, password_set: true })} />
      )}
    </div>
  );
}

export function BackupSettings() {
  const [s, set] = useState<Status>();
  const admin = useRef<HTMLInputElement>(null);
  const addPanel = useRef<HTMLDetailsElement>(null);
  const [notice, place] = useState<"admin" | "form" | "list">("admin");
  const [msg, show] = useState("");
  const [busy, wait] = useState(false);
  const [phrase, setPhrase] = useState("");
  const [repeat, setRepeat] = useState("");
  const [password, pass] = useState("");
  const [form, edit] = useState<Record<string, string>>({ kind: "webdav" });
  const load = (added = false) =>
    api<Status>("/api/backups")
      .then((v) => {
        set(v);

      })
      .catch((e) => show(added ? "账户已保存，但列表刷新失败，请刷新页面核对，勿重复添加。" : e.message));
  useEffect(() => {
    void load();
  }, []);
  async function download(id: string) {
    place("admin");
    if (!password) {
      admin.current?.focus();
      show("请先在本页上方输入管理员密码");
      return;
    }
    wait(true);
    show("正在读取并校验文件…");
    try {
      const res = await fetch("/api/backups", {
        method: "POST",
        redirect: "error",
        mode: "same-origin",
        headers: {
          "Content-Type": "application/json",
          Authorization: "Bearer " + getAuthToken(),
        },
        body: JSON.stringify({ action: "download", password, id }),
      });
      if (!res.ok) throw Error((await res.json()).error || "下载失败");
      const url = URL.createObjectURL(await res.blob());
      const a = document.createElement("a");
      a.href = url;
      a.download = id;
      a.click();
      setTimeout(() => URL.revokeObjectURL(url), 60000);
      show("校验通过，已开始下载");
    } catch (e: any) {
      show(e.message);
    } finally {
      wait(false);
      pass("");
    }
  }
  const [connection, setConnection] = useState<{
    id: string;
    state: "pending" | "success" | "error";
    message: string;
  }>();
  async function testConnection(id: string) {
    wait(true);
    show("");
    setConnection({ id, state: "pending", message: "正在测试连接…" });
    try {
      await api("/api/backups", { method: "POST", body: JSON.stringify({ action: "test", id }) });
      setConnection({ id, state: "success", message: "连接成功。请运行备份任务验证写入权限。" });
    } catch (error) {
      setConnection({ id, state: "error", message: error instanceof Error ? error.message : "连接失败" });
    } finally {
      wait(false);
    }
  }
  async function send(action: string, extra: object) {
    setConnection(undefined);
    const add = action === "add" || action === "edit";
    const needsAdmin = action === "passphrase";
    place(add ? "form" : needsAdmin ? "admin" : "list");
    if (needsAdmin && !password) {
      admin.current?.focus();
      show("请先输入管理员密码");
      return;
    }
    wait(true);
    show("正在处理…");
    try {
      await api("/api/backups", {
        method: "POST",
        body: JSON.stringify({ action, password: needsAdmin ? password : undefined, ...extra }),
      });
      if (action === "passphrase") {
        setPhrase("");
        setRepeat("");
        show("备份密码已保存，将用于此后创建的加密备份。");
      } else if (add) {
        place("list");
        edit({ kind: form.kind });
        if (addPanel.current) addPanel.current.open = false;
        show(action === "edit" ? "账户已更新，原任务绑定已保留。" : "账户已添加，建议先测试连接。");
      } else show("操作已完成");
      await load(add);
      if (add) addPanel.current?.scrollIntoView({ block: "center" });
    } catch (e: any) {
      show(e.message);
    } finally {
      wait(false);
      pass("");
    }
  }
  const original = s?.accounts.find(a => a.id === form.id);
  const changed = original && (original.user !== form.user || original.endpoint !== form.endpoint
    || original.region !== form.region || original.bucket !== form.bucket);
  const oauth = ["google", "onedrive"].includes(form.kind);
  const bucket = ["oss", "cos", "s3"].includes(form.kind);
  const input = (id: string, label: string, secret = false) => (
    <label>
      {label}
      <input
        required={!secret || !original || changed}
        placeholder={secret && original && !changed ? "留空保留原凭证" : undefined}
        type={secret ? "password" : "text"}
        autoComplete="off"
        value={form[id] || ""}
        onChange={(e) => edit({ ...form, [id]: e.target.value })}
      />
    </label>
  );
  return (
    <div className="backup-ui">
      <section className="card">
        <h3 className="card-title">备份存储</h3>
        <p>
          在定时任务中选择「系统备份」，可为每个目标指定目录和保留份数。各云端目标默认加密，可在任务中单独调整。
        </p>
        <label>
          管理员密码（仅设置备份密码或下载备份时填写）
          <input
            type="password"
            ref={admin}
            value={password}
            autoComplete="current-password"
            onChange={(e) => pass(e.target.value)}
          />
        </label>
        {notice === "admin" && <p role="status">{msg}</p>}
        <b>备份密码 · {s?.password_set ? "已设置" : s?.recipient ? "沿用旧公钥" : "未设置"}</b>
        <p>勾选加密的目标共用此密码。请使用独立的长密码并另行保管，忘记后无法用管理员密码重置旧文件。密码加密文件以 .enc 结尾，恢复时使用新版司辰面板程序。</p>
        {s?.recipient && <p className="security-alert">设置密码前继续使用旧公钥。旧备份仍需原私钥，请勿删除。</p>}
        <label>新备份密码（至少 12 个字符）
          <input type="password" autoComplete="new-password" value={phrase}
            onChange={e => setPhrase(e.target.value)} />
        </label>
        <label>确认备份密码
          <input type="password" autoComplete="new-password" value={repeat}
            onChange={e => setRepeat(e.target.value)} />
        </label>
        {phrase && Array.from(phrase.trim()).length < 12 && <small>密码至少需要 12 个字符。</small>}
        {repeat && repeat !== phrase && <p role="alert">两次输入的备份密码不一致。</p>}
        <button className="btn primary"
          disabled={busy || !s || Array.from(phrase.trim()).length < 12 || phrase !== repeat}
          onClick={() => {
            if (!s?.password_set || confirm("仅新备份使用新密码。恢复旧文件仍需原密码，确认更换？"))
              void send("passphrase", { passphrase: phrase });
          }}>
          {s?.password_set ? "更换备份密码" : "保存备份密码"}
        </button>
        <p>恢复密码备份时运行 <code>./checkin-hub-rs backup-restore backup.tar.zst.enc restored</code>，按提示输入备份时使用的密码。</p>
      </section>
      <section className="card">
        <h3 className="card-title">
          <Cloud size={17} /> 云端账户
        </h3>
        {s?.accounts.length === 0 && <p>尚未添加云端账户。本地备份无需添加账户。</p>}

        {s?.accounts.map((a) => (
          <div className="backup-line" key={a.id}>
            <b>
              {a.name} · {providers[a.kind]}
            </b>
            <button className="btn sm" disabled={busy} onClick={() => {
              edit({ ...a });
              show("");
              if (addPanel.current) {
                addPanel.current.open = true;
                addPanel.current.scrollIntoView({ block: "start" });
              }
            }}>编辑</button>
            <button
              className="btn sm"
              disabled={busy}
              aria-describedby={connection?.id === a.id ? `connection-${a.id}` : undefined}
              onClick={() => testConnection(a.id)}
            >
              测试连接
            </button>
            <button
              className="btn sm"
              disabled={busy || form.id === a.id}
              onClick={() =>
                confirm("移除账户？云端文件将保留。") &&
                send("delete", { id: a.id })
              }
            >
              移除
            </button>
            {connection?.id === a.id && (
              <p id={`connection-${a.id}`} className={`connection-result ${connection.state}`} role="status">
                {connection.message}
              </p>
            )}
          </div>
        ))}
        {notice === "list" && <p role="status">{msg}</p>}
        <details ref={addPanel}>
          <summary>{form.id ? "编辑存储账户" : "＋ 添加存储账户"}</summary>
          <form
            onSubmit={(e) => {
              e.preventDefault();
              if (changed && !confirm("现有任务将使用更新后的存储配置。原位置的备份不会自动搬移，确认保存？")) return;
              void send(form.id ? "edit" : "add", { id: form.id, account: form });
            }}
          >
            <label>
              存储服务
              <select
                disabled={!!form.id}
                value={form.kind}
                onChange={(e) => edit({ kind: e.target.value })}
              >
                {Object.entries(providers).map(([k, v]) => (
                  <option value={k} key={k}>
                    {v}
                  </option>
                ))}
              </select>
            </label>
            {input("name", "账户别名")}
            {!oauth &&
              input(
                "endpoint",
                bucket
                  ? form.kind === "s3"
                    ? "HTTPS 服务地址（不含桶名）"
                    : "HTTPS 桶地址（含桶名）"
                  : "WebDAV HTTPS 根地址",
              )}
            {bucket && input("bucket", "存储桶")}
            {form.kind === "s3" && input("region", "Region（R2 填 auto）")}
            {input(
              "user",
              oauth
                ? "Client ID"
                : bucket
                  ? "Access Key ID / Secret ID"
                  : "用户名",
            )}
            {form.kind === "onedrive" ? (
              <label>
                Client Secret（可选）
                <input
                  type="password"
                  value={form.secret || ""}
                  onChange={(e) => edit({ ...form, secret: e.target.value })}
                />
              </label>
            ) : (
              input(
                "secret",
                oauth ? "Client Secret" : bucket ? "Secret Key" : "应用密码",
                true,
              )
            )}
            {oauth && input("token", "OAuth Refresh Token", true)}
            {form.id && <small>{changed ? "连接信息已更改，请重新输入存储服务凭证。" : "密码、密钥和令牌不会回显，留空保留原凭证。"}</small>}
            {notice === "form" && <strong role="status">{msg}</strong>}
            <button className="btn primary" disabled={busy}>
              {form.id ? "保存修改" : "添加账户"}
            </button>
            {form.id && <button type="button" className="btn" disabled={busy} onClick={() => { edit({kind: form.kind}); show(""); if (addPanel.current) addPanel.current.open = false; }}>取消编辑</button>}
          </form>
        </details>
      </section>
      <section className="card">
        <div className="backup-line">
          <b>
            <Database size={16} /> 备份记录
          </b>
          <button className="btn sm" disabled={busy} onClick={() => { place("list"); show(""); void load(); }}>
            <RefreshCw size={13} /> 刷新
          </button>
        </div>
        {!s?.history.length && <p>暂无已保存的任务备份</p>}
        {s?.history.map(({ task, record: r }) => (
          <details key={r.name}>
            <summary>
              {task} ·{" "}
              {r.target === "local"
                ? "本地"
                : s.accounts.find((a) => a.id === r.target)?.name ||
                  "已移除账户"}{" "}
              · {new Date(r.stamp).toLocaleString()} ·{" "}
              {(r.size / 1024).toFixed(1)} KiB
            </summary>
            <p>
              {r.folder}/{r.name}
            </p>
            <small>SHA-256 · {r.sha}</small>
            <p>
              <button
                disabled={busy}
                className="btn sm"
                onClick={() => download(r.name)}
              >
                校验并下载
              </button>
            </p>
          </details>
        ))}
        <p>
          <a
            href="https://github.com/SamProjects/sichen/blob/master/docs/cloud-backup.md"
            target="_blank"
            rel="noopener noreferrer"
          >
            设置与恢复说明 ↗
          </a>
        </p>
      </section>
    </div>
  );
}
