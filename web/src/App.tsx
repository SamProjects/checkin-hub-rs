import {BackupEditor,BackupSettings,initialPlan} from "./Backups";
import React, { useEffect, useRef, useState } from "react";
import {
  LayoutDashboard,
  Clock,
  Rss,
  KeyRound,
  FileCode2,
  Github,
  ScrollText,
  Settings,
  LogOut,
  Play,
  Plus,
  RefreshCw,
  Trash2,
  Pencil,
  CheckCircle2,
  XCircle,
  Zap,
  Bell,
  Shield,
  Save,
  Send,
} from "lucide-react";
import {
  api, applyTheme, clearAuthToken, fmtJitter, fmtMs, getAuthToken, hasRememberedLogin,
  REMEMBERED_TOKEN_KEY, SESSION_EXPIRED_EVENT, storeAuthToken,
} from "./api";
import { Modal, Toast } from "./Modal";

type TabKey = "dashboard" | "tasks" | "subs" | "envs" | "scripts" | "logs" | "settings";
type SettingTab = "backup" | "notify" | "system" | "security" | "loginlogs" | "appearance";

const GH_PROXY_PRESETS = [
  { label: "直连 (无代理)", value: "" },
  { label: "ghfast.top", value: "https://ghfast.top/" },
  { label: "gh-proxy.com", value: "https://gh-proxy.com/" },
  { label: "mirror.ghproxy.com", value: "https://mirror.ghproxy.com/" },
  { label: "ghproxy.net", value: "https://ghproxy.net/" },
];

const CREDENTIAL_GUIDES = [
  {
    label: "阿里云盘 (ALIYUNPAN_REFRESH_TOKEN)",
    origin: "https://www.alipan.com",
    code: "(() => { if (location.origin !== 'https://www.alipan.com') throw new Error('请在 https://www.alipan.com 运行'); const token = JSON.parse(localStorage.getItem('token') || 'null')?.refresh_token; if (typeof token !== 'string' || !token) throw new Error('请先登录阿里云盘'); copy(token); })();",
  },
  {
    label: "恩山无线论坛 (ENSHAN_COOKIE)",
    origin: "https://www.right.com.cn",
    code: "(() => { if (location.origin !== 'https://www.right.com.cn') throw new Error('请在 https://www.right.com.cn 运行'); const cookies = document.cookie; if (!cookies) throw new Error('没有可读取的 Cookie，请查看 Network'); copy(cookies); })();",
  },
  {
    label: "夸克网盘 (QUARK_COOKIE)",
    origin: "https://pan.quark.cn",
    code: "(() => { if (location.origin !== 'https://pan.quark.cn') throw new Error('请在 https://pan.quark.cn 运行'); const cookies = document.cookie; if (!cookies) throw new Error('没有可读取的 Cookie，请查看 Network'); copy(cookies); })();",
  },
];

function normalizePluginUrl(value: unknown): URL | undefined {
  if (typeof value !== "string" || /[\p{Cc}\\]/u.test(value)) return;
  const authority = /^https?:\/\/([^/?#]+)/i.exec(value)?.[1];
  if (!authority || authority.includes("@")) return;
  try {
    const url = new URL(value);
    if (url.hostname && !url.username && !url.password) return url;
  } catch {
    return;
  }
}

type OnlineUpdateStatus = {
  enabled: boolean;
  status: "disabled" | "idle" | "pending" | "running" | "success" | "failed" | "rollback";
  current: string;
};

type UpdateInfo = {
  has_update: boolean;
  online_eligible?: boolean;
  auto_eligible?: boolean;
  review_reason?: string;
  latest: string;
  target: string;
  notes?: string;
};

const updateStatusText: Record<OnlineUpdateStatus["status"], string> = {
  disabled: "在线升级未启用",
  idle: "等待发起升级",
  pending: "升级请求已提交，等待内置升级器处理…",
  running: "正在下载、校验或切换版本，服务可能短暂断开",
  success: "升级完成",
  failed: "升级失败，请查看系统日志",
  rollback: "升级失败，已回滚，请查看系统日志",
};

const projectUrl = "https://github.com/SamProjects/sichen";

const updateTargetKey = "checkin_hub_update_target";

type SubscriptionForm = {
  id?: number;
  name: string;
  url: string;
  batch_size: number;
  stagger_mins: number;
  selected_plugins: string[];
  auto_sync: boolean;
};

const emptySubscription: SubscriptionForm = {
  name: "", url: "", batch_size: 2, stagger_mins: 15, selected_plugins: [], auto_sync: false,
};

type PluginReview = { name: string; domains: string[]; sha256: string };
type PluginWriteResponse = { ok?: boolean; status?: string; error?: string; review?: PluginReview[] };

function hasSecurityAlert(...parts: unknown[]) {
  return parts.some(part => typeof part === "string" && part.includes("安全警报"));
}

export default function App() {
  const [auth, setAuth] = useState<{ initialized: boolean; authenticated: boolean; username: string; version: string } | null>(null);
  const [authUser, setAuthUser] = useState("");
  const [rememberLogin, setRememberLogin] = useState(false);
  const [authError, setAuthError] = useState("");
  const [setupCode, setSetupCode] = useState("");
  const [authPass, setAuthPass] = useState("");
  const [tab, setTab] = useState<TabKey>("dashboard");
  const [toastMsg, setToastMsg] = useState<string | null>(null);

  const [dashboard, setDashboard] = useState<any>(null);
  const [tasks, setTasks] = useState<any[]>([]);
  const [taskFilter, setTaskFilter] = useState("全部");
  const [taskSearch, setTaskSearch] = useState("");
  const [subs, setSubs] = useState<any[]>([]);
  const pendingSubSyncs = useRef(new Set<number>());
  const [syncingSubIds, setSyncingSubIds] = useState(new Set<number>());
  const savingSub = useRef(false);
  const [isSavingSub, setIsSavingSub] = useState(false);
  const [isSavingScript, setIsSavingScript] = useState(false);
  const savingScript = useRef(false);
  const [pluginReview, setPluginReview] = useState<{ files: PluginReview[]; index: number } | null>(null);
  const reviewDecision = useRef<((approved: boolean) => void) | null>(null);
  const reviewQueue = useRef(Promise.resolve());
  const [envs, setEnvs] = useState<any[]>([]);
  const [scripts, setScripts] = useState<any[]>([]);
  const [activeScript, setActiveScript] = useState<{ name: string; content: string }>({ name: "", content: "" });
  const [logs, setLogs] = useState<any[]>([]);
  const [loginLogs, setLoginLogs] = useState<any[]>([]);
  const [settingTab, setSettingTab] = useState<SettingTab>("notify");
  const [theme, setTheme] = useState(localStorage.getItem("checkin_theme") || "system");
  const [ghProxy, setGhProxy] = useState("");
  const [updateInfo, setUpdateInfo] = useState<UpdateInfo | null>(null);
  const [onlineUpdate, setOnlineUpdate] = useState<OnlineUpdateStatus | null>(null);
  const [updateMessage, setUpdateMessage] = useState("");
  const [updating, setUpdating] = useState(false);
  const updateInProgress = useRef(false);

  // Modals
  const [taskModal, setTaskModal] = useState<any | null>(null);
  const [envModal, setEnvModal] = useState<any | null>(null);
  const [envGuideModal, setEnvGuideModal] = useState(false);
  const [subModal, setSubModal] = useState(false);
  const [logModal, setLogModal] = useState<{ title: string; body: string } | null>(null);

  // Forms
  const [subForm, setSubForm] = useState<SubscriptionForm>(emptySubscription);
  const [discoveredPlugins, setDiscoveredPlugins] = useState<{ id: string; file_count: number }[]>([]);
  const [pwdForm, setPwdForm] = useState({ username: "", password: "" });
  const [notifyForm, setNotifyForm] = useState<Record<string, string>>({});

  const closeSubscription = () => {
    setSubModal(false);
    setDiscoveredPlugins([]);
    setSubForm(emptySubscription);
  };

  const toast = (msg: string) => {
    setToastMsg(msg);
    setTimeout(() => setToastMsg(prev => (prev === msg ? null : prev)), 2600);
  };

  const copyGuideCode = async (code: string) => {
    try {
      await navigator.clipboard.writeText(code);
      toast("已复制代码");
    } catch {
      toast("无法访问剪贴板，请手动选中代码复制");
    }
  };

  const boot = async () => {
    const token = getAuthToken();
    const st = await api("/api/auth/status");
    if (getAuthToken() !== token) return;
    if (!st.authenticated && token) clearAuthToken();
    setAuth({
      initialized: st.initialized,
      authenticated: st.authenticated,
      username: st.username || "",
      version: st.version || "0.1.0",
    });
    if (st.authenticated) {
      setPwdForm(f => ({ ...f, username: st.username || "" }));
      loadDashboard();
    }
  };

  useEffect(() => {
    const reload = () => window.location.reload();
    const onStorage = (event: StorageEvent) => {
      if (event.key === REMEMBERED_TOKEN_KEY) reload();
    };
    window.addEventListener(SESSION_EXPIRED_EVENT, reload);
    window.addEventListener("storage", onStorage);
    void boot();
    return () => {
      window.removeEventListener(SESSION_EXPIRED_EVENT, reload);
      window.removeEventListener("storage", onStorage);
    };
  }, []);

  const loadDashboard = async () => {
    try {
      const [stats, scheduled] = await Promise.all([api("/api/dashboard"), api("/api/tasks")]);
      setDashboard(stats);
      setTasks(scheduled);
    } catch (err: any) { toast(err.message); }
  };
  const loadTasks = async () => setTasks(await api("/api/tasks"));
  useEffect(() => {
    if (!auth?.authenticated || tab !== "tasks" || !tasks.some(t => t.active)) return;
    const timer = window.setTimeout(() => loadTasks().catch(e => toast(e.message)), 3000);
    return () => clearTimeout(timer);
  }, [tasks, tab, auth?.authenticated]);

  const readUpdateStatus = async () => {
    const status = await api<OnlineUpdateStatus>("/api/system/update/status", {
      cache: "no-store", signal: AbortSignal.timeout(8000),
    });
    setOnlineUpdate(status);
    return status;
  };

  const waitForUpdate = async (target: string | null) => {
    const deadline = Date.now() + 10 * 60 * 1000;
    while (Date.now() < deadline) {
      await new Promise(resolve => window.setTimeout(resolve, 3000));
      let status: OnlineUpdateStatus;
      try {
        status = await readUpdateStatus();
      } catch {
        setUpdateMessage("暂时无法连接，正在等待服务恢复…");
        continue;
      }
      setUpdateMessage("");
      if (status.status === "pending" && deadline - Date.now() < 9 * 60 * 1000) {
        setUpdateMessage("升级请求仍未处理，请检查面板服务日志和安装目录权限。");
      } else if (status.status === "success") {
        if (!target) return;
        if (status.current?.replace(/^v/i, "") === target.replace(/^v/i, "")) {
          sessionStorage.removeItem(updateTargetKey);
          setUpdateMessage(`已确认升级至 ${status.current}，正在刷新页面…`);
          window.location.reload();
          return;
        }
        setUpdateMessage(`已报告升级完成，正在确认服务版本 ${target}…`);
      } else if (status.status === "failed" || status.status === "rollback" || !status.enabled) {
        sessionStorage.removeItem(updateTargetKey);
        return;
      }
    }
    setUpdateMessage("等待超时，尚未确认升级结果。可重新读取升级状态或查看系统日志。");
  };

  const monitorUpdate = async (target: string | null, request = false) => {
    if (updateInProgress.current) return;
    updateInProgress.current = true;
    setUpdating(true);
    setUpdateMessage("");
    try {
      if (request && target) {
        setUpdateMessage("正在准备升级并备份数据，耗时取决于数据大小…");
        await api("/api/system/update", {
          method: "POST",
          body: JSON.stringify({ version: target, confirmed: true }),
          signal: AbortSignal.timeout(30 * 60 * 1000),
        });
        sessionStorage.setItem(updateTargetKey, target);
        setUpdateMessage(updateStatusText.pending);
      }
      await waitForUpdate(target);
    } catch (error) {
      setUpdateMessage(error instanceof DOMException && error.name === "TimeoutError"
        ? "升级请求等待超时。备份或升级可能仍在进行，请先读取升级状态。"
        : `升级请求失败：${error instanceof Error ? error.message : "请求异常"}`);
    } finally {
      updateInProgress.current = false;
      setUpdating(false);
    }
  };

  const refreshUpdateStatus = async () => {
    try {
      const status = await readUpdateStatus();
      const target = sessionStorage.getItem(updateTargetKey);
      if (status.enabled && (status.status === "pending" || status.status === "running" ||
          (status.status === "success" && target))) {
        void monitorUpdate(target);
      } else {
        sessionStorage.removeItem(updateTargetKey);
        setUpdateMessage("");
      }
    } catch {
      setUpdateMessage("无法读取在线升级状态，仍可通过官方发布页手动升级。");
    }
  };

  useEffect(() => {
    if (auth?.authenticated && tab === "settings" && settingTab === "system" && !updateInProgress.current) {
      void refreshUpdateStatus();
    }
  }, [auth?.authenticated, tab, settingTab]);

  const finishPluginReview = (approved: boolean) => {
    const decide = reviewDecision.current;
    reviewDecision.current = null;
    setPluginReview(null);
    decide?.(approved);
  };

  const postWithPluginReview = async (
    path: string, payload: Record<string, unknown> = {},
  ): Promise<PluginWriteResponse | null> => {
    const token = getAuthToken();
    let body = payload;
    for (;;) {
      if (getAuthToken() !== token) return null;
      const response = await api<PluginWriteResponse>(path, {
        method: "POST", body: JSON.stringify(body),
      });
      if (response.review === undefined) return response;
      const files = response.review;
      if (response.ok !== false || !Array.isArray(files) || files.length === 0 ||
          !files.every(file => file && typeof file.name === "string" &&
            Array.isArray(file.domains) && file.domains.every(domain => typeof domain === "string") &&
            typeof file.sha256 === "string" && /^[0-9a-f]{64}$/i.test(file.sha256))) {
        throw new Error("服务器返回的插件授权清单无效");
      }
      const decision = reviewQueue.current.then(() => {
        if (getAuthToken() !== token) return false;
        return new Promise<boolean>(resolve => {
          reviewDecision.current = resolve;
          setPluginReview({ files, index: 0 });
        });
      });
      reviewQueue.current = decision.then(() => undefined);
      if (!(await decision)) return null;
      body = { ...payload, approvals: files.map(file => file.sha256) };
    }
  };

  const loadSubs = async () => setSubs(await api("/api/subscriptions"));
  const syncSubscription = async (id: number, message = "正在同步...") => {
    const pending = pendingSubSyncs.current;
    if (pending.has(id)) return;
    pending.add(id);
    setSyncingSubIds(new Set(pending));
    toast(message);
    let result: string;
    try {
      const response = await postWithPluginReview(`/api/subscriptions/${id}/sync`);
      result = !response ? "已取消插件授权，未同步脚本"
        : response.ok === true ? response.status || "同步完成"
        : `同步失败：${response.error || response.status || "服务器未确认同步成功"}`;
    } catch (error) {
      result = `同步失败：${error instanceof Error ? error.message : "请求异常"}`;
    }
    try {
      await loadSubs();
    } catch {
      result += "。无法刷新订阅状态";
    } finally {
      pending.delete(id);
      setSyncingSubIds(new Set(pending));
      toast(result);
    }
  };
  const loadEnvs = async () => setEnvs(await api("/api/envs"));
  const loadScripts = async () => setScripts(await api("/api/scripts"));
  const saveScript = async () => {
    if (savingScript.current) return;
    savingScript.current = true;
    setIsSavingScript(true);
    try {
      const response = await postWithPluginReview("/api/scripts", activeScript);
      if (!response) {
        toast("已取消插件授权，未保存脚本");
      } else if (response.ok === true) {
        try {
          await loadScripts();
          toast("脚本已保存");
        } catch {
          toast("脚本已保存，无法刷新脚本列表");
        }
      } else {
        toast(response.error || response.status || "保存脚本失败");
      }
    } catch (error) {
      toast(error instanceof Error ? error.message : "保存脚本失败");
    } finally {
      savingScript.current = false;
      setIsSavingScript(false);
    }
  };
  const loadLogs = async () => setLogs(await api("/api/logs?limit=100"));
  const loadLoginLogs = async () => setLoginLogs(await api("/api/auth/logs"));

  const [channels, setChannels] = useState<Record<string, boolean>>({});
  const loadNotify = async () => {
    const data = await api("/api/notify");
    setChannels(data.channels);
    setNotifyForm({});
  };

  const updateChannels = async (changes: Record<string, unknown>) => {
    try {
      await api("/api/notify", { method: "PUT", body: JSON.stringify(changes) });
      setNotifyForm({});
      await loadNotify();
      toast("通知配置已保存");
    } catch (err: any) { toast(err.message); }
  };

  const switchTab = (next: TabKey) => {
    setTab(next);
    if (next === "dashboard") loadDashboard();
    if (next === "tasks") loadTasks();
    if (next === "subs") loadSubs();
    if (next === "envs") { loadEnvs(); loadScripts(); }
    if (next === "scripts") loadScripts();
    if (next === "logs") loadLogs();
    if (next === "settings") { loadNotify(); loadLoginLogs(); api("/api/system/github-proxy").then(r => setGhProxy(r.proxy || "")).catch(() => {}); }
  };

  const handleAuthSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    setAuthError("");
    try {
      const endpoint = auth?.initialized ? "/api/auth/login" : "/api/auth/setup";
      const res = await api(endpoint, { method: "POST", body: JSON.stringify({ username: authUser, password: authPass, setup_code: auth?.initialized ? undefined : setupCode }) });
      storeAuthToken(res.token, rememberLogin);
      setSetupCode("");
      setAuthPass("");
      toast(auth?.initialized ? "登录成功" : "管理员初始化完成");
      boot();
    } catch (error) {
      setAuthError(error instanceof Error ? error.message : "登录请求失败");
    }
  };

  const logout = async () => {
    try {
      await api("/api/auth/logout", { method: "POST" });
    } catch {
      window.alert("服务器未确认注销。已清除本机会话，请检查网络并重新登录。");
    } finally {
      clearAuthToken();
      window.location.reload();
    }
  };

  if (!auth) return null;

  if (!auth.authenticated) {
    return (
      <div className="auth-shell">
        <div className="auth-card">
          <div className="auth-logo"><Clock size={22} /></div>
          <a className="project-link auth-project-link" href={projectUrl}>
            <Github size={15} aria-hidden="true" /> GitHub 项目源码
          </a>
          <h1>司辰面板 · {auth.initialized ? "管理员登录" : "初始化管理员账号"}</h1>
          <p>{auth.initialized ? "管理自动化任务与环境变量" : "首次启动请设置管理员密码（至少 6 位）以保护 Cookie 与配置安全"}</p>
          <form onSubmit={handleAuthSubmit}>
            {!auth.initialized && <div className="field">
              <label htmlFor="setup-code">初始化码</label>
              <input id="setup-code" type="password" autoComplete="one-time-code" required
                value={setupCode} onChange={e => setSetupCode(e.target.value)} />
              <small>请从主机数据目录中的 setup-code 文件读取。默认路径为 data/setup-code。</small>
            </div>}
            <div className="field">
              <label>用户名</label>
              <input type="text" value={authUser} onChange={e => setAuthUser(e.target.value)} required autoComplete="username" />
            </div>
            <div className="field">
              <label>密码</label>
              <input type="password" value={authPass} onChange={e => setAuthPass(e.target.value)} required minLength={6}
                autoComplete={auth.initialized ? "current-password" : "new-password"} />
            </div>
            <div className="field">
              <label style={{ display: "flex", alignItems: "center", gap: 8 }}>
                <input type="checkbox" checked={rememberLogin} onChange={e => setRememberLogin(e.target.checked)} />
                记住登录状态（7 天）
              </label>
            </div>
            {authError && <p className="security-alert" role="alert">{authError}</p>}
            <button type="submit" className="btn primary" style={{ width: "100%" }}>
              {auth.initialized ? "登录控制台" : "完成初始化"}
            </button>
          </form>
        </div>
        <ProjectFooter />
        {toastMsg && <Toast message={toastMsg} />}
      </div>
    );
  }

  const navItems: { key: TabKey; label: string; icon: React.ReactNode }[] = [
    { key: "dashboard", label: "仪表盘", icon: <LayoutDashboard size={17} /> },
    { key: "tasks", label: "定时任务", icon: <Clock size={17} /> },
    { key: "subs", label: "订阅管理", icon: <Rss size={17} /> },
    { key: "envs", label: "环境变量", icon: <KeyRound size={17} /> },
    { key: "scripts", label: "脚本管理", icon: <FileCode2 size={17} /> },
    { key: "logs", label: "日志管理", icon: <ScrollText size={17} /> },
    { key: "settings", label: "通知与设置", icon: <Settings size={17} /> },
  ];

  const filters: Record<string, (task: any) => boolean> = {
    全部: () => true,
    运行中: t => t.active,
    失败: t => t.last_status === "fail",
    已禁用: t => !t.enabled,
  };
  const visibleTasks = tasks.filter(t => filters[taskFilter](t) &&
    [t.name, t.labels, t.plugin, t.subscription_name].some(v =>
      v?.toLowerCase().includes(taskSearch.trim().toLowerCase())));
  const localTime = (iso?: string) => iso ? new Date(iso).toLocaleString("zh-CN", {
    month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit", second: "2-digit",
    hour12: false
  }) : "—";

  const upcoming = tasks.filter(t => t.next_run_at)
    .sort((a,b) => Date.parse(a.next_run_at) - Date.parse(b.next_run_at)).slice(0, 4);
  const failures = tasks.filter(t => t.last_status === "fail")
    .sort((a,b) => Date.parse(b.last_run_at) - Date.parse(a.last_run_at)).slice(0, 4);
  const openTaskForm = (t?: any) => {
    const unit = t?.jitter_unit || "s";
    const mult = unit === "h" ? 3600 : unit === "m" ? 60 : 1;
    setTaskModal({
      id: t?.id || null,
      backup: initialPlan(t),
      argsText: (t?.args || []).join("\n"),
      timeout: t?.timeout_secs ?? 60,
      name: t?.name || "",
      task_type: t?.task_type || "js",
      plugin: t?.plugin || "",
      command: t?.command || "",
      cron: t?.cron || "15 8 * * *",
      labels: t?.labels || "未分类",
      subscription_name: t?.subscription_name || "",
      notify_success: t?.notify_success ?? true,
      notify_failure: t?.notify_failure ?? true,
      max_retries: t?.max_retries ?? 0,
      retry_cron: t?.retry_cron ?? "",
      jitter_val: t ? (t.jitter_secs || 0) / mult : 120,
      jitter_unit: unit,
    });
  };

  const saveTask = async (e: React.FormEvent) => {
    e.preventDefault();
    const setup = e.currentTarget.querySelector("[data-password-setup]");
    if (setup) {
      setup.scrollIntoView({ block: "center" });
      toast("请先保存备份密码，再保存任务");
      return;
    }
    const mult = taskModal.jitter_unit === "h" ? 3600 : taskModal.jitter_unit === "m" ? 60 : 1;
    const maxRetries = Number(taskModal.max_retries);
    const retryCron = taskModal.retry_cron.trim();
    if (!Number.isInteger(maxRetries) || maxRetries < 0 || maxRetries > 10) {
      toast("追加重试次数须为 0 到 10 的整数");
      return;
    }
    if (maxRetries > 0 && ![5, 6].includes(retryCron.split(/\s+/).length)) {
      toast("开启重试时须填写 5 段或 6 段的重试 Cron");
      return;
    }
    const payload = {
      name: taskModal.name.trim(),
      args: taskModal.task_type === "backup" ? [JSON.stringify(taskModal.backup)] : taskModal.argsText === "" ? [] : taskModal.argsText.split("\n"),
      timeout_secs: Number(taskModal.timeout),
      task_type: taskModal.task_type,
      plugin: taskModal.task_type === "js" ? taskModal.plugin.trim() || null : null,
      command: taskModal.task_type === "exec" ? taskModal.command.trim() || null : null,
      cron: taskModal.cron.trim(),
      labels: taskModal.labels.trim() || "未分类",
      notify_success: taskModal.notify_success,
      notify_failure: taskModal.notify_failure,
      max_retries: maxRetries,
      retry_cron: maxRetries > 0 ? retryCron : "",
      jitter_secs: Math.round((Number(taskModal.jitter_val) || 0) * mult),
      jitter_unit: taskModal.jitter_unit,
    };
    try {
      await api(taskModal.id ? `/api/tasks/${taskModal.id}` : "/api/tasks", {
        method: taskModal.id ? "PUT" : "POST",
        body: JSON.stringify(payload),
      });
      setTaskModal(null);
      toast("任务已保存");
      loadTasks();
    } catch (err: any) { toast(err.message); }
  };

  const runTask = async (task: any) => {
    setTasks(rows => rows.map(row => row.id === task.id ? {...row, active: true} : row));
    setLogModal({ title: `正在执行 ${task.name}...`, body: "⏳ 任务运行中，请稍候..." });
    try {
      const res = await api(`/api/tasks/${task.id}/run`, { method: "POST" });
      setLogModal({ title: `${res.title} (${fmtMs(res.duration_ms)})`, body: res.output || "(无输出)" });
      loadTasks();
    } catch (err: any) {
      setLogModal({ title: `执行失败 ${task.name}`, body: err.message || "请求异常" });
      loadTasks();
    }
  };

  const viewTaskLatestLog = async (taskName: string) => {
    setLogModal({ title: `${taskName} — 最近日志`, body: "⏳ 加载中..." });
    try {
      const list = await api(`/api/logs?task=${encodeURIComponent(taskName)}&limit=1`);
      if (list && list.length > 0) {
        const l = list[0];
        setLogModal({
          title: `${l.task_name} (${l.ok ? "成功" : "失败"} · ${fmtMs(l.duration_ms)} · ${l.created_at.slice(0, 19).replace("T", " ")})`,
          body: `${l.summary}\n\n${l.output || "(无详细输出)"}`,
        });
      } else {
        setLogModal({ title: `${taskName} — 最近日志`, body: "暂无执行记录" });
      }
    } catch (err: any) {
      setLogModal({ title: `${taskName} — 日志加载失败`, body: err.message });
    }
  };

  const saveEnv = async (e: React.FormEvent) => {
    e.preventDefault();
    try {
      await api(envModal.id ? `/api/envs/${envModal.id}` : "/api/envs", {
        method: envModal.id ? "PUT" : "POST",
        body: JSON.stringify({ name: envModal.name.trim(), value: envModal.value, remark: envModal.remark.trim(), enabled: envModal.enabled ?? true }),
      });
      setEnvModal(null);
      toast("环境变量已保存");
      loadEnvs();
    } catch (err: any) { toast(err.message); }
  };

  const saveNotify = async () => {
    const v = (k: string) => (notifyForm[k] || "").trim();
    const am = v("wecom_am").split(",").map(s => s.trim());
    const payload = {
      bark: v("bark_url") ? { enabled: true, url: v("bark_url"), group: v("bark_group") || null } : null,
      serverchan: v("sc_key") ? { enabled: true, send_key: v("sc_key") } : null,
      feishu: v("fs_url") ? { enabled: true, webhook_url: v("fs_url") } : null,
      wecom: v("wecom_url") ? { enabled: true, webhook_url: v("wecom_url") } : null,
      wecom_app: am.length >= 4 && am[0] && am[1] ? { enabled: true, corpid: am[0], corpsecret: am[1], touser: am[2] || "@all", agentid: am[3] } : null,
      dingtalk: v("ding_url") ? { enabled: true, webhook_url: v("ding_url"), secret: v("ding_secret") || null } : null,
      telegram: v("tg_token") && v("tg_chat") ? { enabled: true, bot_token: v("tg_token"), chat_id: v("tg_chat"), api_base: v("tg_base") || null } : null,
      pushplus: v("pp_token") ? { enabled: true, token: v("pp_token") } : null,
      wxpusher: v("wx_token") ? { enabled: true, app_token: v("wx_token"), uids: v("wx_uids") || null } : null,
      gotify: v("gotify_url") && v("gotify_token") ? { enabled: true, url: v("gotify_url"), token: v("gotify_token") } : null,
      ntfy: v("ntfy_url") && v("ntfy_topic") ? { enabled: true, url: v("ntfy_url"), topic: v("ntfy_topic") } : null,
      pushdeer: v("deer_key") ? { enabled: true, key: v("deer_key") } : null,
      pushme: v("pushme_key") ? { enabled: true, key: v("pushme_key") } : null,
      webhook: v("webhook_url") ? { enabled: true, url: v("webhook_url") } : null,
    };
    if ((v("wecom_am") && !payload.wecom_app) || ((v("tg_token") || v("tg_chat") || v("tg_base")) && !payload.telegram)
      || ((v("gotify_url") || v("gotify_token")) && !payload.gotify) || ((v("ntfy_url") || v("ntfy_topic")) && !payload.ntfy)
      || (v("bark_group") && !payload.bark) || (v("wx_uids") && !payload.wxpusher) || (v("ding_secret") && !payload.dingtalk)) {
      return toast("请完整填写需要替换的渠道");
    }
    const changes = Object.fromEntries(Object.entries(payload).filter(([, channel]) => channel !== null));
    if (!Object.keys(changes).length) return toast("请填写需要新增或替换的渠道");
    await updateChannels(changes);
  };

  return (
    <div className="layout">
      <aside className="sidebar">
        <div className="brand">
          <div className="brand-mark"><Clock size={18} /></div>
          <div>
            <div className="brand-name">司辰面板</div>
            <div className="brand-ver">SiChen · v{auth.version}</div>
            <a className="project-link" href={projectUrl}>
              <Github size={14} aria-hidden="true" /> GitHub 项目源码
            </a>
          </div>
        </div>
        <nav className="nav-list">
          {navItems.map(item => (
            <button key={item.key} className={`nav-btn ${tab === item.key ? "active" : ""}`} onClick={() => switchTab(item.key)}>
              {item.icon}
              <span>{item.label}</span>
            </button>
          ))}
        </nav>
        <div className="sidebar-foot">
          <div className="user-chip">
            <div className="avatar">{auth.username.slice(0, 1).toUpperCase()}</div>
            <span>{auth.username}</span>
          </div>
          <button className="btn sm icon-only" onClick={logout} title="注销全部会话"><LogOut size={15} /></button>
        </div>
      </aside>

      <main className="content">
        {/* Dashboard */}
        {tab === "dashboard" && dashboard && (
          <>
            <div className="page-header">
              <div>
                <h1>仪表盘</h1>
                <div className="page-sub">{dashboard.enabled_tasks} / {dashboard.total_tasks} 个任务已启用 · 今日平均耗时 {fmtMs(dashboard.avg_duration_ms)}</div>
              </div>
              <button className="btn sm" onClick={loadDashboard}><RefreshCw size={14} /> 刷新</button>
            </div>
            <div className="kpi-grid">
              <KpiCard label="今日执行" value={dashboard.today_runs} icon={<Zap size={17} />} tone="accent" />
              <KpiCard label="成功率" value={dashboard.today_runs ? `${dashboard.success_rate.toFixed(1)}%` : "—"} icon={<CheckCircle2 size={17} />} tone="success" />
              <KpiCard label="今日成功" value={dashboard.today_success} icon={<CheckCircle2 size={17} />} tone="success" />
              <KpiCard label="今日失败" value={dashboard.today_failed} icon={<XCircle size={17} />} tone={dashboard.today_failed > 0 ? "danger" : undefined} />
            </div>

            <div className="grid-2 overview-lists">
              <section className="card">
                <div className="card-header"><h3 className="card-title">最近失败的任务</h3>
                  <button className="btn sm" onClick={() => {setTaskSearch(""); setTaskFilter("失败"); switchTab("tasks");}}>查看全部</button></div>
                {failures.length === 0 && <p className="page-sub">暂无失败任务</p>}
                {failures.map(t => <button className="overview-row" key={t.id} onClick={() => viewTaskLatestLog(t.name)}>
                  <XCircle size={16} color="var(--danger)" /><strong>{t.name}</strong><time>{localTime(t.last_run_at)}</time>
                </button>)}
              </section>
              <section className="card">
                <div className="card-header"><h3 className="card-title">即将执行</h3><span className="page-sub">浏览器时区 · 不含延迟</span></div>
                {!upcoming.length && <p className="page-sub">暂无已启用的计划</p>}
                {upcoming.map(t => <button className="overview-row" key={t.id} onClick={() => {setTaskSearch(t.name); setTaskFilter("全部"); switchTab("tasks");}}>
                  <Clock size={16} color="var(--accent)" /><strong>{t.name}</strong><time>{localTime(t.next_run_at)}</time>
                </button>)}
              </section>
            </div>
            <div className="card" style={{ marginBottom: 18 }}>
              <div className="card-header"><h3 className="card-title">近 7 日执行趋势</h3></div>
              <TrendChart points={dashboard.trend_7d} />
            </div>

            <div className="grid-2">
              <div className="card">
                <div className="card-header"><h3 className="card-title">今日耗时 Top 5</h3></div>
                <div className="table-wrap">
                  <table>
                    <thead><tr><th>#</th><th>定时任务</th><th>平均耗时</th><th>最长单次</th></tr></thead>
                    <tbody>
                      {dashboard.top_duration.length ? dashboard.top_duration.map((r: any, i: number) => (
                        <tr key={i}><td>{i + 1}</td><td><strong>{r.task_name}</strong></td><td className="mono">{fmtMs(r.avg_ms)}</td><td className="mono">{fmtMs(r.max_ms)}</td></tr>
                      )) : <tr><td colSpan={4} style={{ color: "var(--muted)", textAlign: "center" }}>今日暂无执行记录</td></tr>}
                    </tbody>
                  </table>
                </div>
              </div>
              <div className="card">
                <div className="card-header"><h3 className="card-title">今日执行次数 Top 5</h3></div>
                <div className="table-wrap">
                  <table>
                    <thead><tr><th>#</th><th>定时任务</th><th>次数</th><th>平均耗时</th><th>成功率</th></tr></thead>
                    <tbody>
                      {dashboard.top_runs.length ? dashboard.top_runs.map((r: any, i: number) => (
                        <tr key={i}><td>{i + 1}</td><td><strong>{r.task_name}</strong></td><td>{r.count}</td><td className="mono">{fmtMs(r.avg_ms)}</td><td><span className="badge ok">{r.success_rate.toFixed(1)}%</span></td></tr>
                      )) : <tr><td colSpan={5} style={{ color: "var(--muted)", textAlign: "center" }}>今日暂无执行记录</td></tr>}
                    </tbody>
                  </table>
                </div>
              </div>
            </div>

            <div className="card">
              <div className="card-header"><h3 className="card-title">标签统计</h3></div>
              <div className="table-wrap">
                <table>
                  <thead><tr><th>标签</th><th>任务数</th><th>今日执行</th><th>成功率</th><th>平均耗时</th></tr></thead>
                  <tbody>
                    {dashboard.label_stats.map((r: any) => (
                      <tr key={r.label}><td><span className="badge neutral">{r.label}</span></td><td>{r.task_count}</td><td>{r.today_runs}</td><td>{r.success_rate.toFixed(1)}%</td><td className="mono">{fmtMs(r.avg_ms)}</td></tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </div>
          </>
        )}

        {/* Tasks */}
        {tab === "tasks" && (
          <>
            <div className="page-header">
              <div><h1>定时任务</h1><div className="page-sub">计划时间按浏览器时区显示，实际执行可能有随机延迟</div></div>
              <div className="toolbar">
                <input type="text" placeholder="搜索任务、标签或插件" value={taskSearch} onChange={e => setTaskSearch(e.target.value)} style={{ width: 200 }} />
                <button className="btn primary" onClick={() => openTaskForm()}><Plus size={15} /> 新建任务</button>
              </div>
            </div>
            <div className="task-filters">
              {Object.entries(filters).map(([label, test]) => <button key={label} aria-pressed={label === taskFilter}
                onClick={() => setTaskFilter(label)}>{label} <b>{tasks.filter(test).length}</b></button>)}
              <button aria-label="刷新任务" onClick={loadTasks}><RefreshCw size={15} /></button>
            </div>
            <div className="card table-wrap task-table">
              <table>
                <thead><tr><th>任务 / 来源</th><th>计划 / 延迟</th><th>下次计划</th><th>最近执行</th><th>操作</th></tr></thead>
                <tbody>
                  {!visibleTasks.length && <tr><td colSpan={5}>暂无符合条件的任务</td></tr>}
                  {visibleTasks.map(t => (
                    <tr key={t.id}>
                      <td><strong>{t.name}</strong> {!t.enabled && <span className="badge neutral">停用</span>}
                        <small>{[t.task_type==="backup"?"系统备份":t.plugin || t.command, t.subscription_name, t.labels].filter(Boolean).join(" · ")}</small></td>
                      <td data-label="计划"><span className="mono">{t.cron}</span><small>延迟 {fmtJitter(t.jitter_secs, t.jitter_unit)}</small></td>
                      <td data-label="下次计划">
                        {localTime(t.next_run_at)}
                        {t.retry_at && <small>下次重试 {localTime(t.retry_at)}</small>}
                        {(t.retry_at || t.retry_count > 0) && <small>已重试 {t.retry_count ?? 0} 次</small>}
                      </td>
                      <td data-label="最近执行">{t.last_status ? <><span className={`badge ${t.last_status === "ok" ? "ok" : "fail"}`}>{t.last_status === "ok" ? "成功" : "失败"}</span> {fmtMs(t.last_duration_ms)}</> : "暂无记录"}<small>{localTime(t.last_run_at)}</small></td>
                      <td><div className="task-actions">
                        <button className="btn sm primary" disabled={t.active} onClick={() => runTask(t)}><Play size={12} /> {t.active ? "已排队或执行中" : "运行"}</button>
                        <button className="btn sm" onClick={() => viewTaskLatestLog(t.name)}><ScrollText size={12} /> 日志</button>
                        <button className="btn sm" onClick={async () => { await api(`/api/tasks/${t.id}/toggle`, { method: "POST", body: JSON.stringify({ enabled: !t.enabled }) }); loadTasks(); }}>{t.enabled ? "禁用" : "启用"}</button>
                        <button className="btn sm icon-only" onClick={() => openTaskForm(t)} title="编辑"><Pencil size={13} /></button>
                        <button className="btn sm icon-only danger" onClick={async () => { if (confirm("确认删除？")) { await api(`/api/tasks/${t.id}`, { method: "DELETE" }); loadTasks(); } }} title="删除"><Trash2 size={13} /></button>
                      </div></td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </>
        )}

        {/* Subscriptions */}
        {tab === "subs" && (
          <>
            <div className="page-header">
              <div><h1>订阅管理</h1><div className="page-sub">支持单脚本 .js 或多任务清单 .json，自动按批次错峰创建定时任务</div></div>
              <button className="btn primary" onClick={() => setSubModal(true)}><Plus size={15} /> 添加订阅</button>
            </div>
            <div className="card table-wrap">
              <table>
                <thead><tr><th>订阅名</th><th>脚本 / 清单 URL</th><th>已选插件</th><th>分批错峰</th><th>状态</th><th>操作</th></tr></thead>
                <tbody>
                  {subs.length ? subs.map(s => {
                    const reviewPending = typeof s.last_status === "string" && s.last_status.startsWith("待授权");
                    return (
                      <tr key={s.id}>
                        <td><strong>{s.name}</strong></td>
                        <td className="mono" style={{ maxWidth: 280, overflow: "hidden", textOverflow: "ellipsis" }}>{s.url}</td>
                        <td>
                          {s.selected_plugins?.length
                            ? s.selected_plugins.map((p: string) => <span key={p} className="badge accent mono" style={{ marginRight: 4 }}>{p}</span>)
                            : <span className="badge neutral">全部</span>}
                        </td>
                        <td><span className="badge neutral mono">每 {s.batch_size} 个错峰 {s.stagger_mins}m</span></td>
                        <td>
                          {reviewPending ? <strong className="security-alert">{s.last_status}</strong> : s.last_status || "-"}
                          {s.last_sync_at && <small>{localTime(s.last_sync_at)}</small>}
                          <small>{s.auto_sync ? "自动同步已开启" : "自动同步已关闭"}</small>
                        </td>
                        <td style={{ display: "flex", flexWrap: "wrap", gap: 6 }}>
                          <button className="btn sm primary" disabled={isSavingSub || syncingSubIds.has(s.id)} onClick={() => {
                            if (!savingSub.current) void syncSubscription(s.id);
                          }}><RefreshCw size={12} /> {syncingSubIds.has(s.id) ? "同步中…" : reviewPending ? "审阅并同步" : "同步"}</button>
                          <button className="btn sm" onClick={async () => {
                            setSubForm({ id: s.id, name: s.name, url: s.url, batch_size: s.batch_size, stagger_mins: s.stagger_mins, selected_plugins: s.selected_plugins || [], auto_sync: s.auto_sync === true });
                            setDiscoveredPlugins([]);
                            setSubModal(true);
                            try {
                              const d = await api("/api/subscriptions/discover", { method: "POST", body: JSON.stringify({ url: s.url }) });
                              setDiscoveredPlugins(d.plugins || []);
                            } catch (_) {}
                          }}>编辑订阅</button>
                          <button className="btn sm danger icon-only" onClick={async () => { await api(`/api/subscriptions/${s.id}`, { method: "DELETE" }); loadSubs(); }}><Trash2 size={13} /></button>
                        </td>
                      </tr>
                    );
                  }) : <tr><td colSpan={6} style={{ color: "var(--muted)", textAlign: "center" }}>暂无订阅</td></tr>}
                </tbody>
              </table>
            </div>
          </>
        )}

        {/* Env Vars */}
        {tab === "envs" && (
          <>
            <div className="page-header">
              <div><h1>环境变量</h1><div className="page-sub">仅提供给声明对应字段的 QuickJS 插件。已保存的值无法回显。</div></div>
              <div className="toolbar">
                <button className="btn" onClick={() => setEnvGuideModal(true)}>获取 Cookie / Token 指南</button>
                <button className="btn primary" onClick={() => setEnvModal({ id: null, name: "", value: "", remark: "" })}><Plus size={15} /> 新建变量</button>
              </div>
            </div>
            <div className="card table-wrap">
              <table>
                <thead><tr><th>变量名</th><th>值</th><th>备注</th><th>状态</th><th>操作</th></tr></thead>
                <tbody>
                  {envs.length ? envs.map(e => (
                    <tr key={e.id}>
                      <td className="mono"><strong>{e.name}</strong></td>
                      <td className="mono" style={{ maxWidth: 340, overflow: "hidden", textOverflow: "ellipsis" }}>已隐藏</td>
                      <td>{e.remark || "-"}</td>
                      <td><span className={`badge ${e.enabled ? "ok" : "neutral"}`}>{e.enabled ? "已启用" : "已禁用"}</span></td>
                      <td style={{ display: "flex", gap: 6 }}>
                        <button className="btn sm icon-only" onClick={() => setEnvModal({ id: e.id, name: e.name, value: "", remark: e.remark, enabled: e.enabled })}><Pencil size={13} /></button>
                        <button className="btn sm danger icon-only" onClick={async () => { if (confirm("确认删除？")) { await api(`/api/envs/${e.id}`, { method: "DELETE" }); loadEnvs(); } }}><Trash2 size={13} /></button>
                      </td>
                    </tr>
                  )) : <tr><td colSpan={5} style={{ color: "var(--muted)", textAlign: "center" }}>暂无环境变量</td></tr>}
                </tbody>
              </table>
            </div>
          </>
        )}

        {/* Scripts */}
        {tab === "scripts" && (
          <>
            <div className="page-header">
              <div><h1>脚本管理</h1><div className="page-sub">在线编辑 plugins/ 下的 QuickJS 插件，保存后热生效</div></div>
              <button className="btn primary" onClick={() => setActiveScript({ name: "", content: `// @name    demo\n// @title   自定义签到\n// @domains none\n// @cron    0 8 * * *\n\nexport async function run(ctx) {\n  return { ok: true, summary: "签到成功" };\n}\n` })}><Plus size={15} /> 新建脚本</button>
            </div>
            <div className="split-pane">
              <div className="card">
                {scripts.map(s => (
                  <div key={s.name} className={`script-row ${activeScript.name === s.name ? "active" : ""}`} onClick={async () => { const r = await api(`/api/scripts/${encodeURIComponent(s.name)}`); setActiveScript({ name: s.name, content: r.content }); }}>
                    <span className="mono">{s.name}.js</span>
                    <span style={{ fontSize: 12, color: "var(--muted)" }}>{s.title}</span>
                  </div>
                ))}
              </div>
              <div className="card">
                <div className="card-header">
                  <input type="text" placeholder="插件名 (如 smzdm)" value={activeScript.name} onChange={e => setActiveScript(s => ({ ...s, name: e.target.value }))} style={{ maxWidth: 260 }} className="mono" />
                  <div className="toolbar">
                    <button className="btn sm primary" disabled={isSavingScript} onClick={saveScript}><Save size={13} /> {isSavingScript ? "保存中…" : "保存"}</button>
                    <button className="btn sm danger" onClick={async () => { if (activeScript.name && confirm("确认删除？")) { await api(`/api/scripts/${encodeURIComponent(activeScript.name)}`, { method: "DELETE" }); setActiveScript({ name: "", content: "" }); loadScripts(); } }}><Trash2 size={13} /> 删除</button>
                  </div>
                </div>
                <textarea className="code-editor" value={activeScript.content} onChange={e => setActiveScript(s => ({ ...s, content: e.target.value }))} placeholder="// 选择左侧脚本或新建..." />
              </div>
            </div>
          </>
        )}

        {/* Logs */}
        {tab === "logs" && (
          <>
            <div className="page-header">
              <div><h1>日志管理</h1><div className="page-sub">查看历史任务执行记录与完整输出</div></div>
              <button className="btn sm" onClick={loadLogs}><RefreshCw size={14} /> 刷新</button>
            </div>
            <div className="card table-wrap">
              <table>
                <thead><tr><th>时间</th><th>任务</th><th>结果</th><th>耗时</th><th>摘要</th><th>操作</th></tr></thead>
                <tbody>
                  {logs.length ? logs.map(l => (
                    <tr key={l.id}>
                      <td className="mono">{l.created_at.slice(0, 19).replace("T", " ")}</td>
                      <td><strong>{l.task_name}</strong></td>
                      <td><span className={`badge ${l.ok ? "ok" : "fail"}`}>{l.ok ? "成功" : "失败"}</span></td>
                      <td className="mono">{fmtMs(l.duration_ms)}</td>
                      <td>{hasSecurityAlert(l.summary, l.output) && <strong className="security-alert">安全警报</strong>}{l.summary}</td>
                      <td><button className="btn sm" onClick={() => setLogModal({ title: l.task_name, body: `${l.summary}\n\n${l.output}` })}>详情</button></td>
                    </tr>
                  )) : <tr><td colSpan={6} style={{ color: "var(--muted)", textAlign: "center" }}>暂无日志</td></tr>}
                </tbody>
              </table>
            </div>
          </>
        )}

        {/* Settings */}
        {tab === "settings" && (
          <>
            <div className="page-header">
              <div><h1>通知与系统设置</h1><div className="page-sub">14 种推送渠道（明文 URL）、账号安全与登录审计</div></div>
              <div className="tabs-bar">
                <button className={`tab-pill ${settingTab === "notify" ? "active" : ""}`} onClick={() => setSettingTab("notify")}><Bell size={13} style={{ verticalAlign: -2, marginRight: 5 }} />通知设置</button>
                <button className={`tab-pill ${settingTab === "system" ? "active" : ""}`} onClick={() => setSettingTab("system")}><RefreshCw size={13} style={{ verticalAlign: -2, marginRight: 5 }} />更新与代理</button>
                <button className={`tab-pill ${settingTab === "backup" ? "active" : ""}`} onClick={() => setSettingTab("backup")}>备份存储</button>
                <button className={`tab-pill ${settingTab === "security" ? "active" : ""}`} onClick={() => setSettingTab("security")}><Shield size={13} style={{ verticalAlign: -2, marginRight: 5 }} />安全设置</button>
                <button className={`tab-pill ${settingTab === "loginlogs" ? "active" : ""}`} onClick={() => { setSettingTab("loginlogs"); loadLoginLogs(); }}>登录日志</button>
                <button className={`tab-pill ${settingTab === "appearance" ? "active" : ""}`} onClick={() => setSettingTab("appearance")}>界面外观</button>
              </div>
            </div>

            {settingTab === "backup" && <BackupSettings />}
            {settingTab === "system" && (
              <div className="grid-2">
                <div className="card">
                  <div className="card-header"><h3 className="card-title">GitHub 加速代理</h3></div>
                  <p style={{ fontSize: 13, color: "var(--text-secondary)", marginTop: 0 }}>
                    用于加速订阅脚本拉取与在线更新下载（支持自定义前缀）。
                  </p>
                  <div style={{ display: "flex", flexWrap: "wrap", gap: 6, marginBottom: 14 }}>
                    {GH_PROXY_PRESETS.map(p => (
                      <button key={p.label} type="button" className={`btn sm ${ghProxy === p.value ? "primary" : ""}`} onClick={() => setGhProxy(p.value)}>
                        {p.label}
                      </button>
                    ))}
                  </div>
                  <div className="field">
                    <label>代理前缀 URL（留空表示直连）</label>
                    <input type="text" className="mono" value={ghProxy} onChange={e => setGhProxy(e.target.value)} placeholder="https://ghfast.top/" />
                  </div>
                  <button className="btn primary" onClick={async () => { await api("/api/system/github-proxy", { method: "PUT", body: JSON.stringify({ proxy: ghProxy }) }); toast("GitHub 代理已保存"); }}>
                    <Save size={14} /> 保存代理设置
                  </button>
                </div>

                <div className="card">
                  <div className="card-header"><h3 className="card-title">版本检查</h3></div>
                  <p style={{ fontSize: 13, color: "var(--text-secondary)", marginTop: 0 }}>
                    当前版本：<strong className="mono">v{onlineUpdate?.current || auth.version}</strong>。跨版本系列升级请按发布说明手动操作。
                  </p>
                  <div style={{ display: "flex", flexWrap: "wrap", gap: 8, marginBottom: 14 }}>
                    <button className="btn" disabled={updating} onClick={async () => {
                      toast("正在检查最新版本...");
                      setUpdateInfo(null);
                      void refreshUpdateStatus();
                      try {
                        const info = await api<UpdateInfo>("/api/system/update/check");
                        setUpdateInfo(info);
                        toast(info.has_update ? `发现新版本 ${info.latest}` : "当前已是最新版本");
                      } catch (err: any) { toast(err.message); }
                    }}><RefreshCw size={14} /> 检查更新</button>
                    <button className="btn" disabled={updating} onClick={refreshUpdateStatus}>读取升级状态</button>
                    {onlineUpdate?.enabled && updateInfo?.has_update && updateInfo.online_eligible && (
                      <button className="btn primary"
                        disabled={updating || onlineUpdate.status === "pending" || onlineUpdate.status === "running"}
                        onClick={() => {
                          const review = updateInfo.review_reason ? `\n\n审核提示：${updateInfo.review_reason}` : "";
                          if (window.confirm(`确认升级至 ${updateInfo.latest}？系统会先备份配置、数据和插件。升级时服务可能短暂中断。${review}`)) {
                            void monitorUpdate(updateInfo.latest, true);
                          }
                        }}>在线升级</button>
                    )}
                    <a className="btn" href="https://github.com/SamProjects/sichen/releases/latest"
                       target="_blank" rel="noopener noreferrer">官方发布页（手动升级）</a>
                  </div>
                  {onlineUpdate && !updateMessage && (
                    <p role="status" className={onlineUpdate.status === "failed" || onlineUpdate.status === "rollback" ? "security-alert" : undefined}>
                      {updateStatusText[onlineUpdate.status]}
                      {!onlineUpdate.enabled && <>。请使用官方 Linux 包，在本人拥有且可写的独立目录运行，或由管理员使用 <code>install.sh</code> 注册服务。只读安装请手动升级。</>}
                    </p>
                  )}
                  {updateMessage && <p role="status">{updateMessage}</p>}
                  {updateInfo && (
                    <div style={{ fontSize: 13, background: "var(--surface-subtle)", padding: 12, borderRadius: 8 }}>
                      <div>
                        最新版本：<strong className="mono">{updateInfo.latest || "-"}</strong> · 目标架构：<span className="mono">{updateInfo.target}</span>
                        {!updateInfo.has_update && <span className="badge ok" style={{ marginLeft: 8 }}>已是最新版本</span>}
                      </div>
                      {updateInfo.has_update && (
                        <p style={{ margin: "8px 0 0" }}>
                          {updateInfo.auto_eligible ? "此版本符合自动升级条件。" : "此版本需人工确认或按发布说明升级。"}
                          {updateInfo.review_reason && <> {updateInfo.review_reason}</>}
                        </p>
                      )}
                      {updateInfo.notes && <pre className="log-pre" style={{ marginTop: 8, maxHeight: 160 }}>{updateInfo.notes.replace(/<!-- checkin-hub:auto-safe -->/g, "").trim()}</pre>}
                    </div>
                  )}
                </div>
                <UpdatePolicy canEnable={onlineUpdate?.enabled !== false} />
              </div>
            )}

            {settingTab === "notify" && (
              <>
                <p className="page-sub">已保存的凭证不会回显。留空保留原渠道，修改时请完整重填该渠道。移除会立即生效。</p>
                <div className="task-filters">
                  {Object.entries(channels).map(([name, enabled]) =>
                    <button key={name} onClick={() => {
                      if (confirm(`移除 ${name} 的已保存配置？未保存的内容将丢失。`)) updateChannels({[name]: null});
                    }}>{name} · {enabled ? "已启用" : "停用"} <Trash2 size={13}/></button>)}
                </div>
                <div style={{ display: "flex", justifyContent: "flex-end", gap: 8, marginBottom: 14 }}>
                  <button className="btn" onClick={async () => { await api("/api/notify/test", { method: "POST" }); toast("测试通知已发送"); }}><Send size={14} /> 发送测试通知</button>
                  <button className="btn primary" onClick={saveNotify}><Save size={14} /> 保存配置</button>
                </div>
                <div className="grid-2">
                  <div className="card">
                    <div className="card-header"><h3 className="card-title">Bark / Server酱 / 飞书</h3></div>
                    <NotifyField label="Bark URL" k="bark_url" form={notifyForm} setForm={setNotifyForm} placeholder="https://api.day.app/YOUR_KEY" />
                    <NotifyField label="Bark 分组" k="bark_group" form={notifyForm} setForm={setNotifyForm} placeholder="司辰面板" />
                    <NotifyField label="Server酱 SendKey" k="sc_key" form={notifyForm} setForm={setNotifyForm} />
                    <NotifyField label="飞书机器人 Webhook URL" k="fs_url" form={notifyForm} setForm={setNotifyForm} placeholder="https://open.feishu.cn/open-apis/bot/v2/hook/..." />
                  </div>
                  <div className="card">
                    <div className="card-header"><h3 className="card-title">企业微信 / 钉钉</h3></div>
                    <NotifyField label="企业微信机器人 Webhook URL" k="wecom_url" form={notifyForm} setForm={setNotifyForm} />
                    <NotifyField label="企业微信应用 (corpid,corpsecret,touser,agentid)" k="wecom_am" form={notifyForm} setForm={setNotifyForm} placeholder="ww...,secret,@all,1000002" />
                    <NotifyField label="钉钉机器人 Webhook URL" k="ding_url" form={notifyForm} setForm={setNotifyForm} />
                    <NotifyField label="钉钉加签 Secret (选填)" k="ding_secret" form={notifyForm} setForm={setNotifyForm} />
                  </div>
                  <div className="card">
                    <div className="card-header"><h3 className="card-title">Telegram / PushPlus / WxPusher</h3></div>
                    <NotifyField label="Telegram Bot Token" k="tg_token" form={notifyForm} setForm={setNotifyForm} />
                    <NotifyField label="Telegram Chat ID" k="tg_chat" form={notifyForm} setForm={setNotifyForm} />
                    <NotifyField label="Telegram 反代地址 (选填)" k="tg_base" form={notifyForm} setForm={setNotifyForm} placeholder="https://api.telegram.org" />
                    <NotifyField label="PushPlus Token" k="pp_token" form={notifyForm} setForm={setNotifyForm} />
                    <NotifyField label="WxPusher AppToken" k="wx_token" form={notifyForm} setForm={setNotifyForm} />
                    <NotifyField label="WxPusher UIDs (分号隔开)" k="wx_uids" form={notifyForm} setForm={setNotifyForm} />
                  </div>
                  <div className="card">
                    <div className="card-header"><h3 className="card-title">Gotify / Ntfy / PushDeer / PushMe / Webhook</h3></div>
                    <NotifyField label="Gotify URL" k="gotify_url" form={notifyForm} setForm={setNotifyForm} placeholder="https://gotify.example.com" />
                    <NotifyField label="Gotify Token" k="gotify_token" form={notifyForm} setForm={setNotifyForm} />
                    <NotifyField label="Ntfy URL" k="ntfy_url" form={notifyForm} setForm={setNotifyForm} placeholder="https://ntfy.sh" />
                    <NotifyField label="Ntfy Topic" k="ntfy_topic" form={notifyForm} setForm={setNotifyForm} />
                    <NotifyField label="PushDeer Key" k="deer_key" form={notifyForm} setForm={setNotifyForm} />
                    <NotifyField label="PushMe Key" k="pushme_key" form={notifyForm} setForm={setNotifyForm} />
                    <NotifyField label="自定义 Webhook URL" k="webhook_url" form={notifyForm} setForm={setNotifyForm} />
                  </div>
                </div>
              </>
            )}

            {settingTab === "security" && (
              <>
                <div className="card" style={{ maxWidth: 420 }}>
                  <div className="card-header"><h3 className="card-title">修改管理员用户名与密码</h3></div>
                  <form onSubmit={async e => {
                    e.preventDefault();
                    try {
                      const remember = hasRememberedLogin();
                      const r = await api("/api/auth/password", { method: "POST", body: JSON.stringify(pwdForm) });
                      storeAuthToken(r.token, remember);
                      setAuth(a => a ? { ...a, username: r.username } : null);
                      setPwdForm(f => ({ ...f, password: "" }));
                      toast("已更新");
                    } catch (err: any) { toast(err.message); }
                  }}>
                    <div className="field"><label>新用户名</label><input type="text" value={pwdForm.username} onChange={e => setPwdForm(f => ({ ...f, username: e.target.value }))} required /></div>
                    <div className="field"><label>新密码 (至少 6 位)</label><input type="password" value={pwdForm.password} onChange={e => setPwdForm(f => ({ ...f, password: e.target.value }))} minLength={6} required /></div>
                    <button type="submit" className="btn primary">保存修改</button>
                  </form>
                </div>
                <LoginAlerts />
              </>
            )}

            {settingTab === "loginlogs" && (
              <div className="card table-wrap">
                <table>
                  <thead><tr><th>登录时间</th><th>用户名</th><th>登录 IP</th><th>状态</th></tr></thead>
                  <tbody>
                    {loginLogs.length ? loginLogs.map(l => (
                      <tr key={l.id}>
                        <td className="mono">{l.created_at.slice(0, 19).replace("T", " ")}</td>
                        <td>{l.username}</td>
                        <td className="mono">{l.ip}</td>
                        <td><span className={`badge ${l.ok ? "ok" : "fail"}`}>{l.ok ? "成功" : "失败"}</span></td>
                      </tr>
                    )) : <tr><td colSpan={4} style={{ color: "var(--muted)", textAlign: "center" }}>暂无登录记录</td></tr>}
                  </tbody>
                </table>
              </div>
            )}

            {settingTab === "appearance" && (
              <div className="card" style={{ maxWidth: 360 }}>
                <div className="card-header"><h3 className="card-title">颜色主题</h3></div>
                <div className="field">
                  <select value={theme} onChange={e => { setTheme(e.target.value); applyTheme(e.target.value); }}>
                    <option value="system">跟随系统</option>
                    <option value="light">浅色模式</option>
                    <option value="dark">深色模式</option>
                  </select>
                </div>
              </div>
            )}
          </>
        )}
        <ProjectFooter />
      </main>

      {/* Modals */}
      <Modal open={!!taskModal} title={taskModal?.id ? "编辑任务" : "新建任务"} onClose={() => setTaskModal(null)}>
        {taskModal && (
          <form onSubmit={saveTask}>
            <div className="field"><label>任务名称</label><input type="text" value={taskModal.name} onChange={e => setTaskModal({ ...taskModal, name: e.target.value })} required /></div>
            <div className="field"><label>执行引擎</label>
              <select value={taskModal.task_type} onChange={e => setTaskModal({ ...taskModal, task_type: e.target.value })}>
                <option value="js">QuickJS 插件 (js)</option>
                {!taskModal.subscription_name && <option value="backup">系统备份（内置）</option>}
                <option value="exec">外部程序 (exec)</option>
              </select>
            </div>
            {taskModal.task_type === "backup" ? <BackupEditor plan={taskModal.backup} change={backup=>setTaskModal({...taskModal,backup})}/> : taskModal.task_type === "js"
              ? <div className="field"><label>插件名 (plugins/*.js)</label><input type="text" value={taskModal.plugin} onChange={e => setTaskModal({ ...taskModal, plugin: e.target.value })} placeholder="smzdm" /></div>
              : <div className="field"><label>命令路径</label><input type="text" value={taskModal.command} onChange={e => setTaskModal({ ...taskModal, command: e.target.value })} /></div>}
            {taskModal.task_type === "exec" && <div className="field"><label>命令参数（每行一个，须与本机启用的同名 TOML 任务完全一致）</label>
              <textarea value={taskModal.argsText} onChange={e => setTaskModal({...taskModal, argsText: e.target.value})} /></div>}
            {taskModal.task_type !== "backup" && <div className="field"><label>超时（秒）</label><input required type="number" min="1" value={taskModal.timeout} onChange={e => setTaskModal({...taskModal, timeout: e.target.value})} /></div>}
            <div className="field">
              <label htmlFor="task-cron">Cron 表达式（5、6 或 7 段）</label>
              <input id="task-cron" type="text" className="mono" value={taskModal.cron}
                onChange={e => setTaskModal({ ...taskModal, cron: e.target.value })} required />
              <CronPreview cron={taskModal.cron} />
            </div>
            <div className="field"><label htmlFor="task-labels">标签</label>
              <input id="task-labels" type="text" value={taskModal.labels} onChange={e => setTaskModal({ ...taskModal, labels: e.target.value })} />
            </div>
            {taskModal.subscription_name && (
              <div className="field"><label htmlFor="task-subscription">订阅来源</label>
                <input id="task-subscription" type="text" value={taskModal.subscription_name} readOnly />
              </div>
            )}
            <div className="field">
              <div>任务通知</div>
              <div style={{ display: "flex", flexWrap: "wrap", gap: 16 }}>
                <label><input type="checkbox" checked={taskModal.notify_success}
                  onChange={e => setTaskModal({ ...taskModal, notify_success: e.target.checked })} /> 成功时通知</label>
                <label><input type="checkbox" checked={taskModal.notify_failure}
                  onChange={e => setTaskModal({ ...taskModal, notify_failure: e.target.checked })} /> 失败时通知</label>
              </div>
            </div>
            <div className="field">
              <label htmlFor="task-max-retries">失败后追加重试次数（0 为关闭，最多 10 次）</label>
              <input id="task-max-retries" type="number" min={0} max={10} step={1} required
                value={taskModal.max_retries} onChange={e => setTaskModal({ ...taskModal, max_retries: e.target.value })} />
              <small>仅定时任务失败后重试，只会安排在下一次正常计划时间之前。通知按最终结果发送。重试可能重复执行任务。</small>
            </div>
            {Number(taskModal.max_retries) > 0 && (
              <div className="field">
                <label htmlFor="task-retry-cron">重试 Cron（5 或 6 段）</label>
                <input id="task-retry-cron" type="text" className="mono" required placeholder="*/15 * * * *"
                  value={taskModal.retry_cron} onChange={e => setTaskModal({ ...taskModal, retry_cron: e.target.value })} />
                <CronPreview cron={taskModal.retry_cron} retry />
              </div>
            )}
            <div className="field"><label>随机浮动时间 (避免集中触发被风控)</label>
              <div style={{ display: "grid", gridTemplateColumns: "1fr 110px", gap: 8 }}>
                <input type="number" min={0} step="any" value={taskModal.jitter_val} onChange={e => setTaskModal({ ...taskModal, jitter_val: Number(e.target.value) })} />
                <select value={taskModal.jitter_unit} onChange={e => setTaskModal({ ...taskModal, jitter_unit: e.target.value })}>
                  <option value="s">秒 (s)</option>
                  <option value="m">分钟 (m)</option>
                  <option value="h">小时 (h)</option>
                </select>
              </div>
            </div>
            <div className="modal-foot">
              <button type="button" className="btn" onClick={() => setTaskModal(null)}>取消</button>
              <button type="submit" className="btn primary">保存</button>
            </div>
          </form>
        )}
      </Modal>

      <Modal open={!!envModal} title={envModal?.id ? "编辑环境变量" : "新建环境变量"} onClose={() => setEnvModal(null)}>
        {envModal && (() => {
          const selectedPlugin = scripts.find(s => s.name === envModal.selectedPlugin);
          const pluginUrl = normalizePluginUrl(selectedPlugin?.url);
          const credentialGuide = CREDENTIAL_GUIDES.find(guide =>
            guide.origin === pluginUrl?.origin && guide.code === selectedPlugin?.snippet
          );
          return (
            <form onSubmit={saveEnv}>
              {!envModal.id && scripts.length > 0 && (
                <div className="field">
                  <label>快速关联插件（选填，自动填充变量名与获取指引）</label>
                  <select
                    value={envModal.selectedPlugin || ""}
                    onChange={e => {
                      const p = scripts.find(s => s.name === e.target.value);
                      setEnvModal({
                        ...envModal,
                        selectedPlugin: e.target.value,
                        name: p?.fields?.[0] || envModal.name,
                      });
                    }}
                  >
                    <option value="">— 手动输入变量名 —</option>
                    {scripts.map(s => (
                      <option key={s.name} value={s.name}>
                        {s.title} ({s.fields?.length ? s.fields.join(", ") : s.name})
                      </option>
                    ))}
                  </select>
                </div>
              )}

              {selectedPlugin && (
                <div style={{ background: "var(--surface-subtle)", padding: 12, borderRadius: 8, marginBottom: 14, fontSize: 13 }}>
                  {selectedPlugin.fields?.length > 1 && (
                    <div style={{ display: "flex", flexWrap: "wrap", gap: 6, marginBottom: 8, alignItems: "center" }}>
                      <span style={{ fontSize: 12, color: "var(--text-secondary)" }}>快捷填入变量：</span>
                      {selectedPlugin.fields.map((f: string) => (
                        <button key={f} type="button" className={`btn sm mono ${envModal.name === f ? "primary" : ""}`} onClick={() => setEnvModal({ ...envModal, name: f })}>
                          {f}
                        </button>
                      ))}
                    </div>
                  )}
                  {selectedPlugin.guide && (
                    <div style={{ color: "var(--text-secondary)", marginBottom: pluginUrl || selectedPlugin.snippet ? 8 : 0 }}>
                      {selectedPlugin.guide}
                    </div>
                  )}
                  {pluginUrl && (
                    <a href={pluginUrl.href} target="_blank" rel="noreferrer" className="btn sm primary" style={{ textDecoration: "none", overflowWrap: "anywhere" }}>
                      前往 {pluginUrl.host} ↗
                    </a>
                  )}
                  {selectedPlugin.snippet && (
                    <div style={{ marginTop: 8 }}>
                      {credentialGuide ? (
                        <>
                          <p style={{ color: "var(--text-secondary)", margin: "0 0 8px" }}>
                            在 {credentialGuide.origin} 登录自己的账号后，于浏览器控制台使用此代码。
                          </p>
                          <button type="button" className="btn sm" onClick={() => copyGuideCode(credentialGuide.code)}>复制代码</button>
                        </>
                      ) : (
                        <p style={{ color: "var(--text-secondary)", margin: "0 0 8px" }}>
                          这段代码由插件提供且未经审核，仅供预览。
                        </p>
                      )}
                      <pre className="log-pre" style={{ fontSize: 11.5 }}>{credentialGuide?.code ?? selectedPlugin.snippet}</pre>
                    </div>
                  )}
                </div>
              )}

              <div className="field"><label>变量名 (如 SMZDM_COOKIE)</label><input type="text" className="mono" value={envModal.name} onChange={e => setEnvModal({ ...envModal, name: e.target.value })} required /></div>
              <div className="field"><label>{envModal.id ? "替换变量值（留空保留原值，改名需重填）" : "变量值"}</label><textarea autoComplete="off" spellCheck={false} rows={4} className="mono" value={envModal.value} onChange={e => setEnvModal({ ...envModal, value: e.target.value })} required={!envModal.id} /></div>
              <div className="field"><label>备注</label><input type="text" value={envModal.remark} onChange={e => setEnvModal({ ...envModal, remark: e.target.value })} placeholder="主号" /></div>
              <div className="modal-foot">
                <button type="button" className="btn" onClick={() => setEnvModal(null)}>取消</button>
                <button type="submit" className="btn primary">保存</button>
              </div>
            </form>
          );
        })()}
      </Modal>

      <Modal open={subModal} title={subForm.id ? "编辑订阅 / 选择插件" : "添加插件订阅"} onClose={closeSubscription}>
        <form onSubmit={async e => {
          e.preventDefault();
          const editId = subForm.id;
          if (savingSub.current || (editId !== undefined && pendingSubSyncs.current.has(editId))) return;
          savingSub.current = true;
          setIsSavingSub(true);
          try {
            const res = await api<{ id: number }>(editId ? `/api/subscriptions/${editId}` : "/api/subscriptions", {
              method: editId ? "PUT" : "POST",
              body: JSON.stringify({ ...subForm, auto_add_cron: true }),
            });
            const savedId = editId ?? res.id;
            if (!Number.isInteger(savedId)) throw new Error("服务器未返回订阅编号");
            closeSubscription();
            await syncSubscription(savedId, editId ? "已更新，正在同步所选插件..." : "订阅已添加，正在同步...");
          } catch (error) {
            toast(`保存订阅失败：${error instanceof Error ? error.message : "请求异常"}`);
          } finally {
            savingSub.current = false;
            setIsSavingSub(false);
          }
        }}>
          <div className="field"><label>订阅名称</label><input type="text" value={subForm.name} onChange={e => setSubForm({ ...subForm, name: e.target.value })} required placeholder="sichen-plugins" /></div>
          <div className="field">
            <label>GitHub 仓库地址 / 清单 .json / 单脚本 .js URL</label>
            <div style={{ display: "flex", gap: 6 }}>
              <input type="text" value={subForm.url} onChange={e => setSubForm({ ...subForm, url: e.target.value })} required placeholder="https://github.com/SamProjects/sichen-plugins" />
              <button type="button" className="btn sm" style={{ whiteSpace: "nowrap" }} onClick={async () => {
                if (!subForm.url.trim()) return toast("请先输入仓库 URL");
                toast("正在扫描仓库插件...");
                try {
                  const d = await api("/api/subscriptions/discover", { method: "POST", body: JSON.stringify({ url: subForm.url.trim() }) });
                  setDiscoveredPlugins(d.plugins || []);
                  toast(d.plugins?.length ? `发现 ${d.plugins.length} 个插件文件夹` : "未检测到多插件文件夹（将同步全部脚本）");
                } catch (err: any) { toast(err.message); }
              }}>扫描插件</button>
            </div>
          </div>
          {discoveredPlugins.length > 0 && (
            <div className="field">
              <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", marginBottom: 6 }}>
                <label style={{ margin: 0 }}>勾选要订阅的插件（不勾选则默认全部）</label>
                <div style={{ display: "flex", gap: 6 }}>
                  <button type="button" className="btn sm" onClick={() => setSubForm(f => ({ ...f, selected_plugins: discoveredPlugins.map(p => p.id) }))}>全选</button>
                  <button type="button" className="btn sm" onClick={() => setSubForm(f => ({ ...f, selected_plugins: [] }))}>清空</button>
                </div>
              </div>
              <div style={{ display: "grid", gridTemplateColumns: "repeat(2, minmax(0, 1fr))", gap: 6, padding: 10, background: "var(--surface-subtle)", borderRadius: 8 }}>
                {discoveredPlugins.map(p => {
                  const checked = subForm.selected_plugins.includes(p.id);
                  return (
                    <label key={p.id} style={{ display: "flex", alignItems: "center", gap: 6, margin: 0, cursor: "pointer", fontSize: 13, fontWeight: 500 }}>
                      <input type="checkbox" checked={checked} onChange={() => setSubForm(f => ({
                        ...f,
                        selected_plugins: checked ? f.selected_plugins.filter(x => x !== p.id) : [...f.selected_plugins, p.id],
                      }))} />
                      <span className="mono">{p.id}</span>
                      <span style={{ fontSize: 11, color: "var(--muted)" }}>({p.file_count} 文件)</span>
                    </label>
                  );
                })}
              </div>
            </div>
          )}
          <div className="field"><label>分批次错峰执行设置（每批任务数 / 错峰分钟）</label>
            <div style={{ display: "grid", gridTemplateColumns: "1fr 1fr", gap: 8 }}>
              <input type="number" min={1} value={subForm.batch_size} onChange={e => setSubForm({ ...subForm, batch_size: Number(e.target.value) })} placeholder="每批任务数" />
              <input type="number" min={0} value={subForm.stagger_mins} onChange={e => setSubForm({ ...subForm, stagger_mins: Number(e.target.value) })} placeholder="错峰间隔(分钟)" />
            </div>
          </div>
          <div className="field">
            <label style={{ display: "flex", alignItems: "center", gap: 8 }}>
              <input type="checkbox" checked={subForm.auto_sync} aria-describedby="subscription-auto-sync-help"
                onChange={e => setSubForm({ ...subForm, auto_sync: e.target.checked })} />
              每 24 小时自动同步
            </label>
            <small id="subscription-auto-sync-help">
              默认关闭。开启后，同来源已授权插件的域名声明不变或减少时可自动更新。新增插件、变更来源或新增域名声明时会通知管理员，请在订阅列表审阅并确认。
            </small>
          </div>
          <div className="modal-foot">
            <button type="button" className="btn" onClick={closeSubscription}>取消</button>
            <button type="submit" className="btn primary" disabled={isSavingSub || (subForm.id !== undefined && syncingSubIds.has(subForm.id))}>
              {isSavingSub ? "处理中…" : "保存并同步"}
            </button>
          </div>
        </form>
      </Modal>

      {pluginReview && (() => {
        const { files, index } = pluginReview;
        const file = files[index];
        const last = index === files.length - 1;
        return (
          <Modal open title={`审阅插件联网权限（${index + 1}/${files.length}）`} onClose={() => finishPluginReview(false)}>
            <p className="plugin-review-path"><strong>本次需要授权的插件</strong> <bdi className="mono">{file.name}</bdi></p>
            {file.domains.length ? (
              <>
                <p>允许访问的域名</p>
                <ul className="plugin-review-domains">
                  {file.domains.map((domain, i) => <li key={i}><bdi className="mono">{domain}</bdi></li>)}
                </ul>
              </>
            ) : <p>无授权域名，此插件禁止联网。</p>}
            <p><code>*.example.com</code> 匹配所有层级的子域名，例如 <code>api.example.com</code>，不包含 <code>example.com</code>。</p>
            <p className="security-alert">插件可以向授权域名发送其能访问的数据，包括登录凭据。请先确认插件来源和域名归属。拒绝或关闭会取消整批授权。</p>
            <div className="modal-foot">
              <button type="button" className="btn danger" onClick={() => finishPluginReview(false)}>拒绝整批</button>
              <button type="button" className="btn primary" onClick={() => {
                if (last) finishPluginReview(true);
                else setPluginReview({ files, index: index + 1 });
              }}>{last ? "同意并继续操作" : "同意并审阅下一个"}</button>
            </div>
          </Modal>
        );
      })()}

      <Modal open={!!logModal} title={logModal?.title || "执行日志"} onClose={() => setLogModal(null)}>
        {hasSecurityAlert(logModal?.title, logModal?.body) && <p className="security-alert" role="alert">安全警报</p>}
        <pre className="log-pre">{logModal?.body}</pre>
      </Modal>

      <Modal open={envGuideModal} title="获取 Cookie / Token 指南" onClose={() => setEnvGuideModal(false)}>
        <div style={{ fontSize: 13, lineHeight: 1.65 }}>
          <p style={{ marginTop: 0, color: "var(--text-secondary)" }}>
            登录自己的账号后，可在对应站点的浏览器 <strong>F12 → Console（控制台）</strong> 粘贴运行面板内置代码。代码只将读取到的值写入本机剪贴板。
          </p>

          {CREDENTIAL_GUIDES.map(guide => (
            <div key={guide.origin} className="field">
              <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", marginBottom: 4 }}>
                <label style={{ margin: 0 }}>{guide.label}</label>
                <button type="button" className="btn sm" onClick={() => copyGuideCode(guide.code)}>复制代码</button>
              </div>
              <div style={{ color: "var(--text-secondary)" }}>{guide.origin}</div>
              <pre className="log-pre">{guide.code}</pre>
            </div>
          ))}

          <div style={{ background: "var(--surface-subtle)", padding: 12, borderRadius: 8 }}>
            <strong>获取含 HttpOnly 字段的 Cookie</strong>
            <div style={{ marginTop: 6, color: "var(--text-secondary)" }}>
              控制台只能读取当前页面可访问的 Cookie。需要完整请求头时，打开 <strong>F12 → Network（网络）</strong> 后刷新页面，选择插件指南指定的站点请求，从 Request Headers 复制 <code>Cookie</code>。
            </div>
          </div>
        </div>
      </Modal>

      {toastMsg && <Toast message={toastMsg} />}
    </div>
  );
}

type OnlineUpdatePolicy = { enabled: boolean; mode: "count" | "days"; keep: number };

function UpdatePolicy({ canEnable }: { canEnable: boolean }) {
  const [policy, setPolicy] = useState<OnlineUpdatePolicy | null>(null);
  const [keep, setKeep] = useState("3");
  const [loadAttempt, setLoadAttempt] = useState(0);
  const [saving, setSaving] = useState(false);
  const [feedback, setFeedback] = useState<{ error: boolean; text: string } | null>(null);

  useEffect(() => {
    const controller = new AbortController();
    setFeedback(null);
    void api<OnlineUpdatePolicy>("/api/system/update/policy", { signal: controller.signal }).then(result => {
      if (controller.signal.aborted) return;
      const value = result.keep ?? 3;
      setPolicy({ enabled: result.enabled === true, mode: result.mode === "days" ? "days" : "count", keep: value });
      setKeep(String(value));
    }).catch(error => {
      if (!controller.signal.aborted) {
        setFeedback({ error: true, text: error instanceof Error ? error.message : "无法读取升级策略" });
      }
    });
    return () => controller.abort();
  }, [loadAttempt]);

  const maxKeep = policy?.mode === "days" ? 365 : 30;
  const save = async (event: React.FormEvent) => {
    event.preventDefault();
    if (!policy || saving) return;
    const value = Number(keep);
    if (!Number.isInteger(value) || value < 1 || value > maxKeep) {
      setFeedback({ error: true, text: `保留值须为 1 到 ${maxKeep} 的整数` });
      return;
    }
    setSaving(true);
    setFeedback(null);
    try {
      await api("/api/system/update/policy", {
        method: "POST", body: JSON.stringify({ ...policy, keep: value }),
      });
      setPolicy({ ...policy, keep: value });
      setKeep(String(value));
      setFeedback({ error: false, text: "升级策略已保存" });
    } catch (error) {
      setFeedback({ error: true, text: error instanceof Error ? error.message : "无法保存升级策略" });
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="card">
      <div className="card-header"><h3 className="card-title">自动升级与备份保留</h3></div>
      <p>系统每 6 小时检查一次更新。仅明确标记兼容的紧邻补丁可自动升级。其他更新会提醒管理员人工处理，跨版本系列请遵循发布说明。</p>
      <p>每次在面板手动或自动升级前，系统都会将配置、数据和插件高压缩备份至 <code>data_dir/update-backups</code>。备份失败会中止升级。新备份成功写入后按策略清理旧备份，按天保留会在下次备份时清理过期文件。备份含敏感密钥，请限制访问。</p>
      {policy ? (
        <form onSubmit={save}>
          <div className="field">
            <label><input type="checkbox" checked={policy.enabled} disabled={saving || (!canEnable && !policy.enabled)}
              onChange={e => setPolicy({ ...policy, enabled: e.target.checked })} /> 启用自动升级（默认关闭）</label>
            {!canEnable && <small>当前部署未启用在线升级。按发布说明完成安装或迁移后可开启自动升级；备份保留策略仍可保存。</small>}
          </div>
          <div className="field">
            <label htmlFor="update-backup-mode">备份保留方式</label>
            <select id="update-backup-mode" value={policy.mode} disabled={saving}
              onChange={e => setPolicy({ ...policy, mode: e.target.value === "days" ? "days" : "count" })}>
              <option value="count">按份数保留</option>
              <option value="days">按天数保留</option>
            </select>
          </div>
          <div className="field">
            <label htmlFor="update-backup-keep">保留{policy.mode === "days" ? "天数" : "份数"}（1–{maxKeep}）</label>
            <input id="update-backup-keep" type="number" min={1} max={maxKeep} step={1} required
              value={keep} disabled={saving} onChange={e => setKeep(e.target.value)} />
          </div>
          <button className="btn primary" type="submit" disabled={saving}>{saving ? "正在保存…" : "保存升级策略"}</button>
        </form>
      ) : feedback ? (
        <button className="btn" type="button" onClick={() => setLoadAttempt(attempt => attempt + 1)}>重新加载</button>
      ) : <p role="status">正在读取升级策略…</p>}
      {feedback && <p role="status" className={feedback.error ? "security-alert" : undefined} style={{ marginTop: 8 }}>{feedback.text}</p>}
    </div>
  );
}

type LoginAlertSettings = {
  success: boolean;
  failure: boolean;
  threshold: number;
  lock_enabled: boolean;
  lock_threshold: number;
  lock_minutes: number;
};

type LoginAlertForm = Omit<LoginAlertSettings, "threshold" | "lock_threshold" | "lock_minutes"> & {
  threshold: string;
  lock_threshold: string;
  lock_minutes: string;
};

function LoginAlerts() {
  const [alerts, setAlerts] = useState<LoginAlertForm | null>(null);
  const [loadAttempt, setLoadAttempt] = useState(0);
  const [saving, setSaving] = useState(false);
  const [feedback, setFeedback] = useState<{ error: boolean; text: string } | null>(null);

  useEffect(() => {
    const controller = new AbortController();
    setFeedback(null);
    void api<LoginAlertSettings>("/api/auth/alerts", { signal: controller.signal }).then(result => {
      if (controller.signal.aborted) return;
      setAlerts({
        success: result.success === true,
        failure: result.failure === true,
        threshold: String(result.threshold ?? 5),
        lock_enabled: result.lock_enabled === true,
        lock_threshold: String(result.lock_threshold ?? 5),
        lock_minutes: String(result.lock_minutes ?? 15),
      });
    }).catch(error => {
      if (!controller.signal.aborted) {
        setFeedback({ error: true, text: error instanceof Error ? error.message : "无法读取登录提醒设置" });
      }
    });
    return () => controller.abort();
  }, [loadAttempt]);

  const save = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!alerts || saving) return;
    const threshold = Number(alerts.threshold);
    const lock_threshold = Number(alerts.lock_threshold);
    const lock_minutes = Number(alerts.lock_minutes);
    if (![threshold, lock_threshold].every(value => Number.isInteger(value) && value >= 1 && value <= 100)) {
      setFeedback({ error: true, text: "提醒和锁定阈值均须为 1 到 100 的整数" });
      return;
    }
    if (!Number.isInteger(lock_minutes) || lock_minutes < 1 || lock_minutes > 1440) {
      setFeedback({ error: true, text: "锁定时长须为 1 到 1440 分钟" });
      return;
    }
    setSaving(true);
    setFeedback(null);
    try {
      await api("/api/auth/alerts", {
        method: "POST",
        body: JSON.stringify({ ...alerts, threshold, lock_threshold, lock_minutes } satisfies LoginAlertSettings),
      });
      setFeedback({ error: false, text: "登录安全设置已保存" });
    } catch (error) {
      setFeedback({ error: true, text: error instanceof Error ? error.message : "无法保存登录提醒设置" });
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="card" style={{ maxWidth: 520, marginTop: 16 }}>
      <div className="card-header"><h3 className="card-title">登录提醒与 IP 锁定</h3></div>
      <p>通过已启用的通知渠道发送提醒。成功和连续失败提醒默认关闭。</p>
      {alerts ? (
        <form onSubmit={save}>
          <div className="field">
            <label><input type="checkbox" checked={alerts.success} disabled={saving}
              onChange={e => setAlerts({ ...alerts, success: e.target.checked })} /> 登录成功时通知</label>
            <label><input type="checkbox" checked={alerts.failure} disabled={saving}
              onChange={e => setAlerts({ ...alerts, failure: e.target.checked })} /> 连续登录失败达到阈值时通知</label>
          </div>
          <div className="field">
            <label htmlFor="login-alert-threshold">连续失败阈值</label>
            <input id="login-alert-threshold" type="number" min={1} max={100} step={1} required
              value={alerts.threshold} disabled={saving} onChange={e => setAlerts({ ...alerts, threshold: e.target.value })} />
            <small>按服务接收到连接的 TCP IP 统计。10 分钟内连续失败达到阈值时通知一次，登录成功后清零。</small>
          </div>
          <div className="field">
            <label><input type="checkbox" checked={alerts.lock_enabled} disabled={saving}
              onChange={e => setAlerts({ ...alerts, lock_enabled: e.target.checked })} /> 单 IP 连续登录失败时临时锁定</label>
            <small>默认关闭。按服务看到的 TCP 来源 IP 统计 10 分钟内的连续失败，登录成功后清零。锁定期间的请求不会延长时限。关闭锁定或重启服务会解除现有锁定，重启也会清空失败计数。</small>
            <small>经过反向代理的用户可能共享代理 IP，锁定该 IP 会一起阻止这些用户登录。</small>
          </div>
          <div className="field">
            <label htmlFor="login-lock-threshold">触发锁定的连续失败次数</label>
            <input id="login-lock-threshold" type="number" min={1} max={100} step={1} required
              value={alerts.lock_threshold} disabled={saving} onChange={e => setAlerts({ ...alerts, lock_threshold: e.target.value })} />
          </div>
          <div className="field">
            <label htmlFor="login-lock-minutes">锁定时长（分钟）</label>
            <input id="login-lock-minutes" type="number" min={1} max={1440} step={1} required
              value={alerts.lock_minutes} disabled={saving} onChange={e => setAlerts({ ...alerts, lock_minutes: e.target.value })} />
          </div>
          {alerts.failure && alerts.lock_enabled && Number(alerts.threshold) > Number(alerts.lock_threshold) && (
            <p className="security-alert" role="status">失败提醒阈值高于锁定阈值。同一 IP 会先被锁定，锁定期间的请求不会累计到提醒阈值。</p>
          )}
          <button className="btn primary" type="submit" disabled={saving}>{saving ? "正在保存…" : "保存登录安全设置"}</button>
        </form>
      ) : feedback ? (
        <button className="btn" type="button" onClick={() => setLoadAttempt(attempt => attempt + 1)}>重新加载</button>
      ) : <p role="status">正在读取登录提醒设置…</p>}
      {feedback && <p role="status" className={feedback.error ? "security-alert" : undefined} style={{ marginTop: 8 }}>{feedback.text}</p>}
    </div>
  );
}

type CronPreviewResult = { timezone: string; times: string[] };

const cronPreviewFormat: Intl.DateTimeFormatOptions = {
  year: "numeric", month: "2-digit", day: "2-digit", weekday: "short",
  hour: "2-digit", minute: "2-digit", second: "2-digit", hourCycle: "h23",
};

function formatCronTime(value: string, timezone: string) {
  const date = new Date(value);
  if (!Number.isFinite(date.getTime())) return value;
  try {
    return new Intl.DateTimeFormat("zh-CN", { ...cronPreviewFormat, timeZone: timezone }).format(date);
  } catch {
    // RFC3339 carries the scheduled wall time even if this browser lacks the server's time zone.
    const wallTime = new Date(value.replace(/(?:Z|[+-][0-9]{2}:[0-9]{2})$/, "Z"));
    return new Intl.DateTimeFormat("zh-CN", { ...cronPreviewFormat, timeZone: "UTC" }).format(wallTime);
  }
}

function CronPreview({ cron, retry = false }: { cron: string; retry?: boolean }) {
  const expression = cron.trim();
  const [preview, setPreview] = useState<{
    expression: string; retry: boolean; result: CronPreviewResult | null; error?: string;
  } | null>(null);

  useEffect(() => {
    setPreview(null);
    if (!expression) return;
    const controller = new AbortController();
    const timer = window.setTimeout(async () => {
      try {
        const result = await api<CronPreviewResult>("/api/cron/preview", {
          method: "POST", body: JSON.stringify({ cron: expression, retry }), signal: controller.signal,
        });
        if (typeof result.timezone !== "string" || !Array.isArray(result.times)) {
          throw new Error("服务器返回的预览格式无效");
        }
        if (!controller.signal.aborted) setPreview({ expression, retry, result });
      } catch (error) {
        if (!controller.signal.aborted) {
          setPreview({ expression, retry, result: null, error: error instanceof Error ? error.message : "请求失败" });
        }
      }
    }, 350);
    return () => {
      window.clearTimeout(timer);
      controller.abort();
    };
  }, [expression, retry]);

  const current = preview?.expression === expression && preview.retry === retry ? preview : null;
  const result = current?.result;
  const next = result?.times[0];

  return (
    <div className="cron-preview">
      <div className="cron-preview-status" role="status">
        {!expression ? "输入 Cron 表达式以预览"
          : !current ? "正在计算预览…"
          : current.error ? <span className="cron-preview-error">预览失败：{current.error}</span>
          : !next ? <>该表达式没有未来时刻 <small>（{result?.timezone}）</small></>
          : <>
              <strong>{retry ? "下一候选时间" : "下一次计划"}</strong>
              <time dateTime={next}>{formatCronTime(next, result.timezone)}</time>
              <small>（{result.timezone}）</small>
            </>}
      </div>
      {next && (
        <details className="cron-preview-details">
          <summary>未来 10 次</summary>
          <ol>
            {result.times.slice(0, 10).map((time, index) => (
              <li key={index}><time dateTime={time}>{formatCronTime(time, result.timezone)}</time></li>
            ))}
          </ol>
        </details>
      )}
      <small>{retry
        ? "仅显示表达式候选时间。定时任务失败后，才会按重试次数限制在下轮正常计划前触发。"
        : "预览为 Cron 计划时间，不含随机浮动。"}</small>
    </div>
  );
}

function ProjectFooter() {
  return (
    <footer className="project-footer">
      <span>© 2026 SamProjects</span>
      <span aria-hidden="true">·</span>
      <a href={projectUrl}>{projectUrl}</a>
      <a href="/LICENSE" target="_blank" rel="noopener noreferrer">MIT-No-Claude 2.0 草案 · 未经书面授权禁止用于 Claude</a>
    </footer>
  );
}

function KpiCard({ label, value, icon, tone }: { label: string; value: any; icon: React.ReactNode; tone?: "accent" | "success" | "danger" }) {
  return (
    <div className="kpi-card">
      <div>
        <div className="kpi-label">{label}</div>
        <div className="kpi-val">{value}</div>
      </div>
      <div className={`kpi-icon ${tone || ""}`}>{icon}</div>
    </div>
  );
}

function NotifyField({ label, k, form, setForm, placeholder }: { label: string; k: string; form: Record<string, string>; setForm: any; placeholder?: string }) {
  return (
    <div className="field">
      <label>{label}</label>
      <input type="password" autoComplete="new-password" value={form[k] || ""} onChange={e => setForm((f: any) => ({ ...f, [k]: e.target.value }))} placeholder={placeholder} />
    </div>
  );
}

function TrendChart({ points }: { points: { date: string; total: number; success: number; failed: number }[] }) {
  const w = 840, h = 200, padL = 36, padR = 18, padT = 18, padB = 28;
  const maxVal = Math.max(4, ...points.map(p => p.total));
  const xStep = (w - padL - padR) / Math.max(1, points.length - 1);
  const yOf = (v: number) => padT + (h - padT - padB) * (1 - v / maxVal);
  const coords = points.map((p, i) => [padL + i * xStep, yOf(p.total)]);
  const line = coords.map(([x, y], i) => `${i ? "L" : "M"}${x.toFixed(1)},${y.toFixed(1)}`).join(" ");
  const area = `${line} L${coords[coords.length - 1][0].toFixed(1)},${h - padB} L${coords[0][0].toFixed(1)},${h - padB} Z`;

  return (
    <svg viewBox={`0 0 ${w} ${h}`} style={{ width: "100%", height: 210 }}>
      <defs>
        <linearGradient id="trendFill" x1="0" y1="0" x2="0" y2="1">
          <stop offset="0%" stopColor="#2563eb" stopOpacity="0.28" />
          <stop offset="100%" stopColor="#2563eb" stopOpacity="0.01" />
        </linearGradient>
      </defs>
      {[0, 0.5, 1].map((t, i) => {
        const y = padT + (h - padT - padB) * t;
        return <line key={i} x1={padL} x2={w - padR} y1={y} y2={y} stroke="var(--border)" strokeDasharray="3 3" />;
      })}
      <path d={area} fill="url(#trendFill)" />
      <path d={line} fill="none" stroke="#2563eb" strokeWidth="2.5" strokeLinecap="round" strokeLinejoin="round" />
      {coords.map(([x, y], i) => (
        <g key={i}>
          <circle cx={x} cy={y} r="4.5" fill="var(--surface)" stroke="#2563eb" strokeWidth="2.5">
            <title>{`${points[i].date}: 共 ${points[i].total} 次 (成功 ${points[i].success}, 失败 ${points[i].failed})`}</title>
          </circle>
          <text x={x} y={h - 6} textAnchor="middle" fill="var(--muted)" fontSize="11">{points[i].date}</text>
        </g>
      ))}
    </svg>
  );
}
