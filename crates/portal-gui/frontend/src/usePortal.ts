import { computed, onMounted, onUnmounted, reactive, ref, watch } from 'vue'
import type { AccountInfo, DesktopBridge, Diagnostic, InterfaceInfo, LogEntry, Rate, RefreshReport, Session, Settings, Snapshot, UiPreferences, Unlisten, UpdateInfo, UpdatePhase } from './types'

export const defaultSettings = (): Settings => ({ server: 'http://172.18.100.65/lfradius/', auth_url: 'http://172.18.100.65/lfradius/web/admin/login', probe_url: 'http://captive.apple.com/hotspot-detect.html', paip: '172.18.100.65', basip: '', probe_enabled: true, campus_network_detection: false, campus_cidrs: ['172.18.0.0/16'], refresh_policy: 'one_minute', poll_jitter: 'low', traffic_enabled: false, credential_store: 'system', interface_name: '', bypass_proxy: true, username: '', reconnect_mode: 'disabled', run_mode: 'lightweight', service_enabled: false, show_sessions: false, log_enabled: false, theme_mode: 'system' })
export const emptySnapshot = (): Snapshot => ({ sessions: [], rates: {}, selected_id: null, authenticated: false, one_session: true, background_paused: true, status: 'idle', message: '填写账号后连接校园网', account: null, collect_age_ms: null, collector_stalled: false })
export function normalizeSettings(value: Settings): Settings {
  const next = { ...value }
  // 仅内存模式只决定密码放在哪里：重连与后台服务是独立选项，仍按用户选择保存。
  if (next.credential_store === 'memory') next.username = ''
  return next
}
export function formatBytes(value: number | undefined | null): string {
  if (value == null || !Number.isFinite(value) || value < 0) return '—'
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB']
  let unit = 0
  while (value >= 1024 && unit < units.length - 1) { value /= 1024; unit++ }
  return `${value.toFixed(1)} ${units[unit]}`
}
export const formatRate = (value: number | null | undefined): string => value == null ? '等待更新' : `${formatBytes(value)}/s`
// 日志弹窗的滚动去向：跟随最新（贴底）还是停在用户当前看的位置。
// 用户没动过滚轮、没记下锚点、或者锚点那条已经被 300 条上限回收，都回到贴底。
export function logScrollTarget(following: boolean, anchor: number | null, entries: LogEntry[]): 'bottom' | 'hold' {
  if (following || anchor == null) return 'bottom'
  return entries.some(entry => entry.sequence === anchor) ? 'hold' : 'bottom'
}
// 后台计费未更新时返回的是空速率（None）而不是 0：只有真正算出区间时才认为有结果。
const isRateReady = (rate: Rate | undefined): rate is Rate => !!rate && (rate.upload_bps != null || rate.download_bps != null || rate.sample_seconds != null)
export function formatDuration(value: number): string { return [Math.floor(value / 3600), Math.floor(value % 3600 / 60), value % 60].map(v => String(v).padStart(2, '0')).join(':') }
export function mask(value: string): string { const chars = [...value]; return chars.length > 4 ? `${chars.slice(0, 2).join('')}***${chars.slice(-2).join('')}` : '****' }
const demoSessions = (): Session[] => [
  { radacctid: '90001', username: 'demo-student', framedipaddress: '192.0.2.10', acctstarttime: '', acctsessiontime: 720, acctinputoctets: 327680000, acctoutputoctets: 5927054868 },
  { radacctid: '90002', username: 'demo-student', framedipaddress: '192.0.2.20', acctstarttime: '', acctsessiontime: 1200, acctinputoctets: 102400, acctoutputoctets: 2097152 },
]
const phaseLabels: Record<string, string> = { discovering: '正在寻找认证页', reading_form: '正在读取认证表单', authenticating: '正在提交认证', waiting_portal: '正在等待 Portal 认证', waiting_dial: '正在等待代拨结果', accepted: 'Portal 已确认成功' }
const demoAccount: AccountInfo = { plan: '电信100M包年', bandwidth: '100Mbps', expires_on: '2027-10-01', unpurchased: false }
const demoDiagnostic: Diagnostic = { auth: 'reachable', auth_latency_ms: 3, internet_direct: 'reachable', internet: 'reachable', internet_latency_ms: 38 }
export function createPortalState(bridge?: DesktopBridge) {
  const demo = ref(!bridge), busy = ref(false), ready = ref(false), page = ref(0)
  const version = ref('0.5.19')
  const saved = ref(defaultSettings()), draft = reactive(defaultSettings()), snapshot = ref(emptySnapshot())
  const networkInterfaces = ref<InterfaceInfo[]>([])
  const username = ref(''), password = ref(''), portalUrl = ref(''), phase = ref(''), notice = ref('')
  const preferencesBusy = ref(false), logEntries = ref<LogEntry[]>([]), logsOpen = ref(false), sessionPickerOpen = ref(false)
  const diagnostic = ref<Diagnostic | null>(null), diagnosing = ref(false)
  const updatePhase = ref<UpdatePhase>('idle'), updateInfo = ref<UpdateInfo | null>(null), updateError = ref('')
  let logEpoch = 0, demoSequence = 0, logTimer: ReturnType<typeof setInterval> | undefined, snapshotTimer: ReturnType<typeof setInterval> | undefined
  // 上一次拿到更新结果的时间，用来丢弃短时间内重复的检查。
  let updateCheckedAt = 0
  // 上一次真正算出来的区间速率。后台计费未更新时接口会返回空速率，
  // 此时继续展示这份结果，屏幕上的数值不会退回“等待更新”。
  let lastRate: { id: string; rate: Rate } | null = null
  const selected = computed(() => snapshot.value.sessions.find(row => row.radacctid === snapshot.value.selected_id))
  const hasUnsavedConnectionSettings = computed(() => {
    const keys: (keyof Settings)[] = ['server', 'auth_url', 'probe_url', 'paip', 'basip', 'probe_enabled', 'campus_network_detection', 'refresh_policy', 'poll_jitter', 'traffic_enabled', 'credential_store', 'interface_name', 'bypass_proxy', 'reconnect_mode', 'run_mode', 'service_enabled']
    const value=normalizeSettings(draft)
    return keys.some(key=>value[key]!==saved.value[key])
  })
  const rate = computed(() => selected.value ? snapshot.value.rates[selected.value.radacctid] : undefined)
  // 已认证、但还没确定要管理哪条会话。后端遇到"多条新增会话"时会放弃自动绑定
  // （挑错会让流量显示成别人的，还会把别人的掉线误判成本机掉线去重连），
  // 这时 selected_id 为空、流量没有数据，列表必须有入口，否则用户无路可走。
  // 后台暂时没有返回会话记录（sessions 为空）也算在内：会话区仍要显示刷新入口，
  // 但必须明确这是“没有可管理记录”，不能误导用户去选择一条不存在的会话。
  //
  // 唯独 `offline` 例外：系统凭证模式下确认下线只清 `selected`，后台客户端还在，
  // `authenticated` 仍为 true；用户刚主动下线，不能反过来提示"认证已成功，请选择会话"。
  const needsSelection = computed(() => snapshot.value.authenticated && !snapshot.value.selected_id && snapshot.value.status !== 'offline')
  const isOnline = computed(() => ['accepted', 'session_online'].includes(snapshot.value.status))
  const serviceRunning = computed(() => !!phase.value || snapshot.value.authenticated || ['authenticating', 'accepted', 'session_online', 'backend'].includes(snapshot.value.status))
  const disconnectIntent = computed(() => isOnline.value || !!selected.value || (snapshot.value.status === 'unknown' && snapshot.value.authenticated))
  // 认证已成功但后台没有任何会话时，无法确定下线目标；不要把主按钮显示成
  // 「下线」后再打开一个空选择器。用户仍可用会话区的刷新按钮重试。
  const primaryActionUnavailable = computed(() => snapshot.value.status === 'accepted' && !selected.value && snapshot.value.sessions.length === 0)
  const primaryLabel = computed(() => busy.value ? '处理中…' : primaryActionUnavailable.value ? '暂无可下线会话' : disconnectIntent.value ? '下线' : '上线')
  const title = computed(() => ({ idle: '尚未连接', authenticating: '正在认证', accepted: '认证成功', backend: '已登录后台', session_online: '所选会话在线', offline: '已下线', error: '连接失败', unknown: '下线待确认' })[snapshot.value.status] ?? snapshot.value.status)
  const confirmation = ref<{ title: string; text: string; label: string } | null>(null)
  let confirmResolve: ((ok: boolean) => void) | undefined
  let disposed = false
  const unlisteners: Unlisten[] = []
  const notify = (text: unknown) => { notice.value = String(text) }
  function demoLog(code: string, message: string) {
    if (!demo.value || !saved.value.log_enabled) return
    logEntries.value = [...logEntries.value, { sequence: ++demoSequence, timestamp_ms: Date.now(), level: 'info' as const, code, message: `${message}（模拟）` }].slice(-300)
  }
  async function readLogs() {
    if (!saved.value.log_enabled || demo.value) return
    const epoch = logEpoch
    try {
      const entries = await bridge!.core.invoke<LogEntry[]>('read_logs')
      if (epoch === logEpoch && saved.value.log_enabled && !disposed) logEntries.value = entries
    } catch { if (epoch === logEpoch && logsOpen.value) notify('读取日志失败，请稍后重试') }
  }
  async function clearLogs() {
    logEpoch++
    if (!demo.value) { try { await bridge!.core.invoke('clear_logs') } catch { notify('清空日志失败'); return } }
    logEntries.value = []
  }
  async function openLogs() { if (!saved.value.log_enabled) return; logsOpen.value = true; await readLogs() }
  async function updatePreferences(patch: Partial<UiPreferences>) {
    if (preferencesBusy.value || !ready.value) return
    preferencesBusy.value = true
    try {
      const value: UiPreferences = { show_sessions: saved.value.show_sessions, log_enabled: saved.value.log_enabled, theme_mode: saved.value.theme_mode, refresh_policy: saved.value.refresh_policy, traffic_enabled: saved.value.traffic_enabled, ...patch }
      const result = demo.value ? value : await bridge!.core.invoke<UiPreferences>('save_preferences', { value })
      const wasLogging = saved.value.log_enabled
      Object.assign(saved.value, result); Object.assign(draft, result)
      if (!result.log_enabled) { logEpoch++; logEntries.value = []; logsOpen.value = false }
      else if (!wasLogging) demoLog('log.enabled', '已开启本次会话日志')
    } catch (error) { notify(error) } finally { preferencesBusy.value = false }
  }
  async function primaryAction() {
    if (busy.value || !ready.value || primaryActionUnavailable.value) return
    if (!disconnectIntent.value) { await connect(); return }
    if (!selected.value) { sessionPickerOpen.value = true; return }
    await disconnect()
  }
  async function selectForDisconnect(id: string) {
    await select(id)
    if (snapshot.value.selected_id !== id) return
    sessionPickerOpen.value = false
    await disconnect()
  }
  function clearFields() { username.value = ''; password.value = ''; portalUrl.value = '' }
  // 换会话、下线、清除时丢弃旧基线，避免新会话沿用上一次的数值（首次连接必然没有“上一个结果”）。
  function resetRate() { lastRate = null }
  // 后台这次没算出新区间时，把上次的结果填回去继续展示，并返回 true 供调用方决定要不要提示。
  function receive(value: Snapshot): boolean {
    const id = value.selected_id
    const ready = id ? value.rates[id] : undefined
    let unchanged = false
    // 关掉后台流量统计时接口不再计算速率：直接丢弃基线，免得开关来回切时复活旧数值。
    if (!saved.value.traffic_enabled) lastRate = null
    else if (id && isRateReady(ready)) lastRate = { id, rate: ready }
    else if (id && lastRate?.id === id && value.sessions.some(row => row.radacctid === id)) {
      value = { ...value, rates: { ...value.rates, [id]: lastRate.rate } }
      unchanged = true
    }
    // 后台快照只同步连接状态。轮询与后台事件每两秒就会来一次，收到未认证的
    // offline/unknown/error 时清空输入，会让用户永远填不完表单。临时凭据只由
    // 明确的动作释放：连接提交后、下线、清除会话、退出应用与销毁状态。
    snapshot.value = value
    return unchanged
  }
  async function run(action: () => Promise<void>) {
    if (busy.value || !ready.value) return
    busy.value = true
    try { await action() } catch (error) {
      notify(error)
      if (bridge && !demo.value) { try { receive(await bridge.core.invoke<Snapshot>('snapshot')) } catch { /* Keep the original error visible. */ } }
    } finally { busy.value = false; phase.value = '' }
  }
  function ask(title: string, text: string, label: string): Promise<boolean> {
    if (confirmation.value || busy.value) return Promise.resolve(false)
    confirmation.value = { title, text, label }
    return new Promise(resolve => { confirmResolve = resolve })
  }
  function answer(ok: boolean) { confirmation.value = null; const resolve = confirmResolve; confirmResolve = undefined; resolve?.(ok) }
  async function connect(backendOnly = false) {
    if (hasUnsavedConnectionSettings.value) {page.value=1;notify('连接设置已更改，请先保存设置再上线');return;}
    await run(async () => {
      resetRate()
      if (demo.value) {
        clearFields()
        for (const status of backendOnly ? ['登录后台'] : ['提交认证', '等待代拨结果']) {
          demoLog('auth.phase', status)
          phase.value = status; await new Promise(resolve => setTimeout(resolve, 300))
        }
        receive({ ...emptySnapshot(), status: backendOnly ? 'backend' : 'accepted', message: '模拟流程完成，没有访问校园网', authenticated: true, one_session: saved.value.credential_store === 'memory', sessions: demoSessions(), selected_id: backendOnly ? null : '90001', account: demoAccount })
        page.value = 0; return
      }
      if ((!username.value || !password.value) && saved.value.credential_store === 'memory') { page.value = 1; notify('请填写账号和密码'); return }
      let user = username.value, secret = password.value, entry = portalUrl.value
      password.value = ''
      phase.value = '正在认证'
      try {
        receive(await bridge!.core.invoke<Snapshot>('connect', { username: user, password: secret, portalUrl: entry, backendOnly }))
        page.value = 0
      } finally { user = ''; secret = ''; entry = ''; if (saved.value.credential_store === 'memory') clearFields() }
    })
  }
  async function refresh() {
    await run(async () => {
      demoLog('sessions.read', '读取后台会话列表')
      // 演示模式没有真实采集，按“已提交”走同一条分支。
      const report: RefreshReport = demo.value
        ? { state: 'applied', message: '后台计费尚未更新（模拟）', snapshot: { ...snapshot.value, rates: {}, message: '后台计费尚未更新（模拟）' } }
        : await bridge!.core.invoke<RefreshReport>('refresh')
      // 三种结果的快照都要落地：被取代或闸门挡住时，后端给的也是当前最新状态。
      const unchanged = receive(report.snapshot)
      // 只有 applied 才是这次刷新成功；其余两种沿用后端文案，不宣称成功。
      // “与上次一致”只属于成功刷新；后台轮询走同一个 receive，但不会打扰用户。
      if (report.state === 'applied') notify(unchanged ? '刷新成功，后台返回一致流量' : '刷新成功')
      else notify(report.message)
    })
  }
  // 点击检测卡片时跑一次：失败原因用 snackbar 提示，卡片里只保留外网延迟。
  async function diagnose() {
    if (busy.value || !ready.value || diagnosing.value) return
    busy.value = true; diagnosing.value = true
    demoLog('network.diagnose', '检测认证服务器与外网连通性')
    try {
      diagnostic.value = demo.value ? demoDiagnostic : await bridge!.core.invoke<Diagnostic>('diagnose')
      const result = diagnostic.value
      if (result.auth !== 'reachable') notice.value = '无法访问到认证服务器，请检查设备是否处于校园网'
      else if (result.internet === 'captive') notice.value = '当前被认证页拦截，请先完成校园网认证'
      else if (result.internet !== 'reachable') notice.value = '运营商外网不可达，校园网可能存在故障'
      // 外网通但直连那路不通：多半是代理/VPN 接管了 DNS 与路由，只用提示解释差异。
      else if (result.internet_direct !== 'reachable') notice.value = '直连探测未通过，当前经代理或 VPN 上网'
    } catch (error) { notify(error) } finally { busy.value = false; diagnosing.value = false }
  }
  async function select(id: string) { await run(async () => { receive(demo.value ? { ...snapshot.value, selected_id: id } : await bridge!.core.invoke<Snapshot>('select_session', { id })) }) }
  async function disconnect() {
    const id = selected.value?.radacctid
    if (!id || !await ask('下线所选会话', `仅下线会话 ${id}，手动下线会暂停自动重拨。`, '确认下线')) return
    await run(async () => {
      resetRate()
      try {
        demoLog('session.disconnect', '请求指定会话下线')
        if (demo.value) receive({ ...snapshot.value, status: 'offline', message: '所选会话已确认下线（模拟）', authenticated: saved.value.credential_store !== 'memory', sessions: saved.value.credential_store === 'memory' ? [] : snapshot.value.sessions.filter(s => s.radacctid !== id), selected_id: null, rates: {} })
        else receive(await bridge!.core.invoke<Snapshot>('disconnect', { id }))
        demoLog('session.disconnected', '已确认下线并释放本地会话')
      } finally { if (saved.value.credential_store === 'memory') clearFields() }
    })
  }
  // 直接清除，不做二次确认：只释放本地凭据与 Cookie，不向校园网发送下线请求。
  // “远端可能仍在线上”这层提醒改由状态行承担（后端返回同样的说明）。
  async function forget() {
    await run(async () => {
      resetRate()
      receive(demo.value ? { ...emptySnapshot(), message: '本地会话已清除；这不代表远端已经下线（模拟）' } : await bridge!.core.invoke<Snapshot>('forget'))
      clearFields()
    })
  }
  async function save() {
    if (draft.service_enabled !== saved.value.service_enabled && !demo.value) {
      if (!await ask('更改后台启动', draft.service_enabled ? '将为当前用户写入登录时启动任务，Windows 会请求一次管理员授权。只有保存设置后才会执行。' : '将停用当前用户的登录启动任务，Windows 会请求一次管理员授权。只有保存设置后才会执行。', '保存更改')) return
    }
    await run(async () => {
      let secret = password.value
      try {
        const value = normalizeSettings({ ...draft, username: username.value })
        const result = demo.value ? value : await bridge!.core.invoke<Settings>('save_settings', { value, password: secret })
        saved.value = { ...result }; Object.assign(draft, result); snapshot.value.one_session = result.credential_store === 'memory'
        // Keep unsaved transient credentials in this window until login/end of session.
        // Only an explicit "remember" saves them to the OS credential store.
        if (result.credential_store !== 'memory') password.value = ''
        notify(demo.value ? '演示设置已更新，仅在此窗口中生效' : '设置已保存')
      } finally { secret = '' }
    })
  }
  async function openSite() { await run(async () => { if (demo.value) notify('演示模式不会打开真实认证后台'); else await bridge!.core.invoke('open_auth_site', { url: saved.value.auth_url }) }) }
  async function openRepository() {
    await run(async () => {
      if (bridge) await bridge.core.invoke('open_repository')
      else if (typeof window !== 'undefined') window.open('https://github.com/miaoermua/DGCU-Net-Portal', '_blank', 'noopener,noreferrer')
    })
  }
  async function openUrl(url: string) {
    await run(async () => {
      if (bridge) await bridge.core.invoke('open_external', { url })
      else if (typeof window !== 'undefined') window.open(url, '_blank', 'noopener,noreferrer')
    })
  }
  // 只查版本号，不做下载安装：Arch 包的二进制归 pacman 记账，AppImage / zip 也要用户自己挑，
  // 所以拿到结果后交给系统浏览器打开 Release 页面就够了。
  // force 给“刷新”按钮用：按钮常驻就该一按就查，否则自动检查刚跑完的一分钟内点了没反应，
  // 未认证的 GitHub API 限额只有 60 次/小时/IP，所以复用只留给自动检查那条路径。
  async function checkUpdate(force = false) {
    if (demo.value || !bridge || updatePhase.value === 'checking') return
    // 关于页来回切换时不必反复请求：一分钟内的结果直接复用。
    if (!force && updateInfo.value && Date.now() - updateCheckedAt < 60_000) return
    updatePhase.value = 'checking'
    try {
      const info = await bridge.core.invoke<UpdateInfo>('check_update')
      if (disposed) return
      updateCheckedAt = Date.now(); updateInfo.value = info
      updatePhase.value = info.newer ? 'available' : 'latest'
    } catch (error) {
      // Rust 侧的 10 秒超时和网络错误都带着说明返回，原样展示给用户。
      if (disposed) return
      updateInfo.value = null; updateError.value = String(error); updatePhase.value = 'error'
    }
  }
  async function openUpdate() { if (updateInfo.value?.url) await openUrl(updateInfo.value.url) }
  async function refreshInterfaces() {
    if (!bridge || demo.value || !ready.value) return
    try { networkInterfaces.value = await bridge.core.invoke<InterfaceInfo[]>('list_interfaces') }
    catch (error) { notify(error) }
  }
  async function pollSnapshot() {
    if (!bridge || demo.value || busy.value || !ready.value || disposed) return
    try { receive(await bridge.core.invoke<Snapshot>('snapshot')) } catch { /* daemon may be starting or stopped */ }
  }
  async function close() {
    if (!await ask('退出并停止后台服务', saved.value.credential_store === 'memory' ? '将退出 GUI、停止后台服务，并清除本地临时凭据；远端会话可能继续在线。' : '将退出 GUI 并停止后台认证服务；远端会话不会自动下线。', '退出并停止')) return
    await run(async () => { clearFields(); if (bridge) await bridge.core.invoke('exit_app') })
  }
  function simulateUpdate() {
    if (!demo.value || busy.value || !snapshot.value.sessions.length) return
    const sessions = snapshot.value.sessions.map(s => ({ ...s, acctsessiontime: s.acctsessiontime + 60, acctinputoctets: s.acctinputoctets + 614400, acctoutputoctets: s.acctoutputoctets + 62914560 }))
    receive({ ...snapshot.value, sessions, rates: Object.fromEntries(sessions.map(s => [s.radacctid, { upload_bps: 10240, download_bps: 1048576, sample_seconds: 60 }])), message: '后台计费更新：最近 60 秒平均下载 1 MiB/s（模拟）' })
  }
  async function initialize() {
    try {
      if (bridge) {
        const initial = await bridge.core.invoke<{ demo: boolean; settings: Settings; version?: string }>('initial')
        version.value = initial.version ?? version.value
        demo.value = initial.demo; saved.value = { ...defaultSettings(), ...initial.settings }; Object.assign(draft, saved.value)
        try {
          const listed = await bridge.core.invoke<unknown>('list_interfaces')
          networkInterfaces.value = Array.isArray(listed) ? listed as InterfaceInfo[] : []
        } catch { networkInterfaces.value = [] }
        username.value = initial.settings.credential_store === 'memory' ? '' : initial.settings.username
        for (const [name, handler] of [
          ['auth-phase', (payload: string) => { phase.value = phaseLabels[payload] ?? '正在连接' }],
          ['snapshot', (payload: Snapshot) => { if (!busy.value && !demo.value) receive(payload) }],
          ['quit-request', () => { void close() }],
        ] as const) {
          const unlisten = await bridge.event.listen(name, ({ payload }) => (handler as (value: unknown) => void)(payload))
          if (disposed) unlisten(); else unlisteners.push(unlisten)
        }
      }
      snapshot.value.one_session = saved.value.credential_store === 'memory'
      ready.value = true
      if (bridge && !demo.value) snapshotTimer = setInterval(() => { void pollSnapshot() }, 2000)
    } catch (error) { notify(`启动失败：${String(error)}`) }
  }
  const stopLogWatch = watch(logsOpen, open => {
    if (logTimer) clearInterval(logTimer)
    if (open) logTimer = setInterval(() => { void readLogs() }, 1000)
  })
  // 进入关于页（page 2）时自动检查一次更新。
  const stopUpdateWatch = watch(page, value => { if (value === 2) void checkUpdate() })
  function dispose() { disposed = true; stopLogWatch(); stopUpdateWatch(); if (logTimer) clearInterval(logTimer); if (snapshotTimer) clearInterval(snapshotTimer); logEpoch++; logEntries.value = []; unlisteners.splice(0).forEach(stop => stop()); clearFields(); answer(false) }
  return { demo, busy, ready, page, draft, saved, snapshot, username, password, portalUrl, networkInterfaces, selected, rate, needsSelection, isOnline, serviceRunning, title, phase, notice, confirmation, answer, connect, refresh, diagnose, diagnostic, diagnosing, select, disconnect, forget, save, openSite, close, simulateUpdate, initialize, dispose, preferencesBusy, logEntries, logsOpen, sessionPickerOpen, primaryLabel, primaryActionUnavailable, primaryAction, selectForDisconnect, openLogs, readLogs, clearLogs, updatePreferences, version, openRepository, openUrl, updatePhase, updateInfo, updateError, checkUpdate, openUpdate, refreshInterfaces, hasUnsavedConnectionSettings }
}
export function usePortal() { const state = createPortalState(window.__TAURI__); onMounted(state.initialize); onUnmounted(state.dispose); return state }
