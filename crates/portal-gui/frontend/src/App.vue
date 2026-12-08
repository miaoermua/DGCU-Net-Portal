<script setup lang="ts">
import { computed, nextTick, onUnmounted, ref, watch } from 'vue'
import { MotionConfig } from 'motion-v'
import { MiuixArrowPreference, MiuixBasicComponent, MiuixButton, MiuixCard, MiuixDropdownPreference, MiuixIcon, MiuixIconButton, MiuixProgressIndicator, MiuixSwitchPreference, MiuixSnackbarHost, showSnackbar, setThemeMode } from 'miuix-vue'
import { Clear, Close, File, Forward, Info, Link, Refresh, SearchDevice, Settings as SettingsIcon, Update } from 'miuix-vue/icons'
import { usePortal, formatBytes, formatRate, formatDuration, logScrollTarget, mask } from './usePortal'
import { licenseGroups, licenseNotice } from './licenses'
import appIcon from '../../icons/icon.png'

const { demo, busy, ready, page, draft, saved, snapshot, username, password, portalUrl, networkInterfaces, selected, rate, needsSelection, isOnline, title, phase, notice, confirmation, answer, connect, refresh, diagnose, diagnostic, diagnosing, select, forget, save, openSite, simulateUpdate, preferencesBusy, logEntries, logsOpen, sessionPickerOpen, primaryLabel, primaryActionUnavailable, primaryAction, selectForDisconnect, openLogs, clearLogs, updatePreferences, version, openRepository, openUrl, updatePhase, updateInfo, updateError, checkUpdate, openUpdate, refreshInterfaces, close, hasUnsavedConnectionSettings, serviceRunning } = usePortal()
watch(() => saved.value.theme_mode, value => setThemeMode(value), { immediate: true })
const styleNonce = document.querySelector<HTMLStyleElement>('#motion-csp')?.nonce || undefined
const locked = computed(() => busy.value || !ready.value)
// Settings are persisted through the daemon and can be edited while a session
// is online; changing them does not terminate the current daemon session.
const settingsLocked = computed(() => locked.value)
// 采集停滞提示：只说明"这份会话数据可能不是最新的"，不改变在线状态与认证结论。
// 阈值由 daemon 判定（30 秒），这里只负责措辞。
const staleNotice = computed(() => {
  if (!snapshot.value.collector_stalled) return ''
  const seconds = Math.round((snapshot.value.collect_age_ms ?? 0) / 1000)
  const age = seconds >= 60 ? `${Math.floor(seconds / 60)} 分钟` : `${seconds} 秒`
  return `后台已 ${age}没有取得新会话数据，当前显示的是最后一次确认的状态`
})
const dialog = ref<HTMLDialogElement>()
const logDialog = ref<HTMLDialogElement>(), sessionDialog = ref<HTMLDialogElement>(), licenseDialog = ref<HTMLDialogElement>()
let previousFocus: HTMLElement | null = null
let logFocus: HTMLElement | null = null, sessionFocus: HTMLElement | null = null, licenseFocus: HTMLElement | null = null
watch(notice, message => { if (message) { void showSnackbar({ message, withDismissAction: true, duration: 6000 }); notice.value = '' } })
watch(confirmation, async value => {
  if (value) { previousFocus = document.activeElement as HTMLElement; await nextTick(); dialog.value?.showModal(); dialog.value?.querySelector<HTMLButtonElement>('button')?.focus() }
  else { dialog.value?.close(); previousFocus?.focus() }
})
onUnmounted(() => dialog.value?.close())
watch(logsOpen, async open => {
  if (open) { logFocus = document.activeElement as HTMLElement; await nextTick(); logDialog.value?.showModal(); logDialog.value?.querySelector<HTMLButtonElement>('button')?.focus(); logsFollow = true; logsAnchor = null; moveLogsToBottom() }
  else { logDialog.value?.close(); logFocus?.focus() }
})
watch(sessionPickerOpen, async open => {
  if (open) { sessionFocus = document.activeElement as HTMLElement; await nextTick(); sessionDialog.value?.showModal() }
  else { sessionDialog.value?.close(); sessionFocus?.focus() }
})
// 会话卡片点击/回车选中；重复点同一张卡不再发起多余的后台往返。
function pickSession(id: string) {
  if (locked.value || id === snapshot.value.selected_id) return
  void select(id)
}
const licensesOpen = ref(false)
watch(licensesOpen, async open => {
  if (open) { licenseFocus = document.activeElement as HTMLElement; await nextTick(); licenseDialog.value?.showModal(); licenseDialog.value?.querySelector<HTMLButtonElement>('button')?.focus() }
  else { licenseDialog.value?.close(); licenseFocus?.focus() }
})
onUnmounted(() => { logDialog.value?.close(); sessionDialog.value?.close(); licenseDialog.value?.close() })
const logTime = (value: number) => new Date(value).toLocaleTimeString('zh-CN', { hour12: false })
// 日志列表按 sequence 升序，最新在末尾。默认吸附到底部跟随新日志；
// 一旦用户把滚轮/键盘滚离底部，就记下视口顶部那条日志的 sequence 与像素偏移，
// 之后每秒刷新按这个锚点回填滚动位置，不再跟随。
// 只有锚点那条被 300 条上限回收了，才重新吸附到底。
const logsBody = ref<HTMLElement | null>(null)
let logsFollow = true
let logsAnchor: number | null = null
let logsAnchorOffset = 0
function moveLogsToBottom() { const body = logsBody.value; if (body) body.scrollTop = body.scrollHeight }
function onLogsScroll() {
  const body = logsBody.value
  if (!body) return
  if (body.scrollHeight - body.scrollTop - body.clientHeight <= 2) { logsFollow = true; logsAnchor = null; return }
  logsFollow = false
  const top = body.getBoundingClientRect().top
  for (const line of body.querySelectorAll<HTMLElement>('[data-sequence]')) {
    const rect = line.getBoundingClientRect()
    if (rect.bottom <= top) continue
    logsAnchor = Number(line.dataset.sequence)
    logsAnchorOffset = rect.top - top
    return
  }
  logsAnchor = null
}
watch(logEntries, () => {
  const body = logsBody.value
  if (!body) return
  // 锚点那条已被 300 条上限回收时这里也返回 bottom，等于重新吸附到底。
  if (logScrollTarget(logsFollow, logsAnchor, logEntries.value) === 'bottom') {
    logsFollow = true; logsAnchor = null; moveLogsToBottom(); return
  }
  if (logsAnchor == null) return
  const anchor = body.querySelector<HTMLElement>(`[data-sequence="${logsAnchor}"]`)
  if (!anchor) { logsFollow = true; logsAnchor = null; moveLogsToBottom(); return }
  body.scrollTop += anchor.getBoundingClientRect().top - body.getBoundingClientRect().top - logsAnchorOffset
}, { flush: 'post' })
const account = computed(() => snapshot.value.account)
// 未订购的账号后台把套餐名写成“学生”：卡片直接说明 Free，不显示套餐名，也不套“读取中”的灰字。
const accountPlan = computed(() => { const value = account.value; return !value ? '—' : value.unpurchased ? 'Free' : value.bandwidth || value.plan || '—' })
const accountPlanNote = computed(() => {
  const value = account.value
  if (!value) return '登录后台后读取'
  if (value.unpurchased) return '未购买套餐，仅限公共区域'
  return value.plan && value.plan !== value.bandwidth ? value.plan : '认证系统未报告套餐'
})
const accountExpiryNote = computed(() => {
  const value = account.value
  if (!value) return '登录后台后读取'
  if (value.expires_on) return '认证计费到期日'
  // 未订购本来就没有到期时间，不写成“认证系统没报告”，免得看起来像读取失败。
  return value.unpurchased ? '未购买套餐，无到期时间' : '认证系统未报告到期时间'
})
// 未订购账号只在公共区域能上网：认证成功后提示一次；套餐信息晚于状态到达时也能补上。
watch([isOnline, () => !!account.value?.unpurchased], ([online, unpurchased]) => {
  if (online && unpurchased) notice.value = '当前未购买套餐，使用环境仅限公共区域。'
})
// 这里统计的是后台返回的会话记录，不等价于 Portal 认证是否成功；空列表只说明
// 当前没有可管理的记录，不能据此断言设备实际上已离线。
// 在线会话即在线设备：每条会话对应一台设备。后台暂未同步出会话记录（等待同步、
// 查询失败）时无从判断真实数量，显示 — 而不是 0，更不能据此断言设备已离线。
const deviceCount = computed(() => snapshot.value.sessions.length ? String(snapshot.value.sessions.length) : '—')
const deviceNote = computed(() => {
  if (!snapshot.value.authenticated) return '登录后台后读取'
  return snapshot.value.sessions.length ? '同一账号的在线设备' : '正在等待后台同步'
})
const emptySessionTitle = computed(() => snapshot.value.authenticated ? '正在等待后台同步' : '暂无在线会话')
const waitingText = computed(() => snapshot.value.status === 'backend'
  ? '已登录后台，正在等待后台同步；稍后会自动重试，也可以手动刷新。'
  : '认证成功，正在等待后台同步；稍后会自动重试，也可以手动刷新。')
const emptySessionDescription = computed(() => snapshot.value.authenticated
  ? waitingText.value
  : '上线或登录后台后，即可查看和管理连接。')
const emptySessionNotice = computed(() => {
  if (snapshot.value.sessions.length > 1) return '检测到多条在线会话，请选择本机对应的那一条；选择前不显示流量数据。'
  if (snapshot.value.sessions.length) return '认证已成功，请选择要管理的会话。'
  return snapshot.value.status === 'backend' ? '已登录后台，正在等待后台同步。' : '认证成功，正在等待后台同步。'
})
// 检测成功时卡片里只放外网延迟，其他结论交给 snackbar 提示。
const diagnoseStatus = computed(() => {
  if (!diagnostic.value) return { value: '未检测', note: '点击卡片检测一次连通性', waiting: true }
  const { auth, internet, internet_latency_ms } = diagnostic.value
  if (auth !== 'reachable') return { value: '不通', note: '认证服务器不可达，点击重新检测', waiting: true }
  // 代理/VPN 让直连探测失败时，解释文案会撑破卡片，改由 diagnose() 弹一次提示；
  // 卡片只要能测到延迟就回到默认结论。
  if (internet === 'reachable') return { value: internet_latency_ms == null ? '已连通' : `${internet_latency_ms} ms`, note: '认证服务器与外网均正常', waiting: false }
  if (internet === 'captive') return { value: '受限', note: '被认证页拦截，点击重新检测', waiting: true }
  return { value: '不通', note: '外网不可达，点击重新检测', waiting: true }
})
const selectedInterface = computed(() => networkInterfaces.value.find(item => item.name === draft.interface_name) || networkInterfaces.value.find(item => !item.internal && item.ipv4 && item.mac))
const credentialStoreItems = ['系统凭证（推荐）', '配置文件（明文，仅测试）', '仅一次会话']
const credentialStoreIndex = computed({ get: () => ({ system: 0, file: 1, memory: 2 }[draft.credential_store]), set: (value: number) => { draft.credential_store = (['system', 'file', 'memory'] as const)[value] ?? 'system' } })
const reconnectItems = ['禁用', '新建后上线', '终止后重上']
const reconnectIndex = computed({ get: () => ({ disabled: 0, new_session: 1, terminate_and_reconnect: 2 }[draft.reconnect_mode]), set: (value: number) => { draft.reconnect_mode = (['disabled', 'new_session', 'terminate_and_reconnect'] as const)[value] ?? 'disabled' } })
const runModeItems = ['常规', '托盘启动', '轻量模式']
const runModeIndex = computed({ get: () => ({ standard: 0, tray_startup: 1, lightweight: 2 }[draft.run_mode]), set: (value: number) => { draft.run_mode = (['standard', 'tray_startup', 'lightweight'] as const)[value] ?? 'lightweight' } })
const runModeSummary = computed(() => ({ standard: '启动显示窗口；关闭后收进托盘常驻', tray_startup: '启动时隐藏窗口；关闭后收进托盘常驻', lightweight: '启动显示窗口；关闭即释放界面与托盘，仅保留独立的后台服务' }[draft.run_mode]))
const refreshEnabled = computed({ get: () => draft.refresh_policy !== 'disabled', set: (value: boolean) => { draft.refresh_policy = value ? 'one_minute' : 'disabled'; void updatePreferences({ refresh_policy: draft.refresh_policy }) } })
const jitterItems = ['低（±5%）', '中（±10%）', '高（±20%）', '禁用（0%）']
const jitterIndex = computed({ get: () => ({ low: 0, medium: 1, high: 2, disabled: 3 }[draft.poll_jitter]), set: (value: number) => { draft.poll_jitter = (['low', 'medium', 'high', 'disabled'] as const)[value] ?? 'low' } })
const themeItems = ['跟随系统', '浅色', '深色']
const themeIndex = computed({ get: () => ({ system: 0, light: 1, dark: 2 }[saved.value.theme_mode]), set: (value: number) => { void updatePreferences({ theme_mode: (['system', 'light', 'dark'] as const)[value] ?? 'system' }) } })
const navIcons = [Link, SettingsIcon, Info]
const settingsNoticeShown = ref(false)
let settingsApplyTimer: ReturnType<typeof setTimeout> | undefined
const watchedSettings = computed(() => [draft.server, draft.auth_url, draft.probe_url, draft.paip, draft.basip, draft.probe_enabled, draft.campus_network_detection, draft.refresh_policy, draft.poll_jitter, draft.traffic_enabled, draft.credential_store, draft.interface_name, draft.bypass_proxy, draft.reconnect_mode, draft.run_mode, draft.service_enabled].join('|'))
const advancedSettingsDirty = computed(() => [draft.server, draft.auth_url, draft.probe_url, draft.paip, draft.basip].some((value, index) => value !== [saved.value.server, saved.value.auth_url, saved.value.probe_url, saved.value.paip, saved.value.basip][index]))
watch(watchedSettings, () => {
  if (!ready.value || busy.value || preferencesBusy.value || !hasUnsavedConnectionSettings.value) return
  if (advancedSettingsDirty.value) {
    if (!settingsNoticeShown.value) {
      settingsNoticeShown.value = true
      notice.value = '高级连接参数已修改，请点击顶部保存设置后应用'
    }
    return
  }
  if (serviceRunning.value) {
    if (!settingsNoticeShown.value) {
      settingsNoticeShown.value = true
      notice.value = '认证服务正在运行，设置尚未应用；停止服务后会自动保存，或点击顶部保存设置'
    }
    return
  }
  if (settingsApplyTimer) clearTimeout(settingsApplyTimer)
  settingsApplyTimer = setTimeout(() => { void save() }, 500)
})
watch(serviceRunning, running => {
  if (!running) {
    settingsNoticeShown.value = false
    if (hasUnsavedConnectionSettings.value && !advancedSettingsDirty.value) {
      if (settingsApplyTimer) clearTimeout(settingsApplyTimer)
      settingsApplyTimer = setTimeout(() => { void save() }, 500)
    }
  }
})
onUnmounted(() => { if (settingsApplyTimer) clearTimeout(settingsApplyTimer) })
const interfaceItems = computed(() => [{ text: '自动选择活动网卡', summary: '使用第一个可用 IPv4/MAC 接口' }, ...networkInterfaces.value.map(item => ({ text: item.name, summary: `${item.ipv4 || '无 IPv4'} · ${item.mac || '无 MAC'}`, disabled: !item.ipv4 || !item.mac }))])
const interfaceIndex = computed({ get: () => { const index = networkInterfaces.value.findIndex(item => item.name === draft.interface_name); return index < 0 ? 0 : index + 1 }, set: (value: number) => { draft.interface_name = value === 0 ? '' : (networkInterfaces.value[value - 1]?.name ?? '') } })
const interfaceSummary = computed(() => {
  if (!selectedInterface.value) return demo ? 'Demo 不读取本机网卡' : '未找到带 IPv4 和 MAC 的活动网卡'
  const address = `${selectedInterface.value.ipv4 || '无 IPv4'} · ${selectedInterface.value.mac || '无 MAC'}`
  return draft.interface_name ? `${selectedInterface.value.name} · ${address}` : `自动选择 · ${address}`
})
// 关于页的更新提示：只说清“有没有新版本、去哪里看”，打开的动作交给系统浏览器完成。
// 不在这里下载或替换自身，Arch 包等渠道仍由用户自己的包管理器更新。
const updateTitle = computed(() => (updatePhase.value === 'available' && updateInfo.value ? `发现新版本 ${updateInfo.value.latest}` : '检查更新'))
const updateSummary = computed(() => {
  switch (updatePhase.value) {
    case 'checking': return '正在连接 GitHub，10 秒无响应即停止'
    case 'available': return updateInfo.value ? `当前 ${updateInfo.value.current} · 请在你的平台或系统包管理器里完成更新` : ''
    case 'latest': return `已是最新版本 ${updateInfo.value?.current ?? version.value}`
    case 'error': return updateError.value
    default: return demo ? '演示模式不访问 GitHub' : '进入本页时自动检查一次'
  }
})
// 整行点击：有新版本就打开 Release 页面，检测失败时就地重试（force 让重试不受一分钟复用影响）。
function updateAction() { return updatePhase.value === 'error' ? checkUpdate(true) : openUpdate() }
</script>

<template>
  <MotionConfig :nonce="styleNonce" reduced-motion="user">
  <div class="portal-app">
    <nav class="top-navigation gnome-navigation" aria-label="主导航"><button v-for="(label, index) in ['网络', '设置', '关于']" :key="label" type="button" :class="{ active: page === index }" @click="page = index"><MiuixIcon class="m-navigation-bar__icon" :icon="navIcons[index]" :size="20" /><span>{{ label }}</span></button></nav>
    <div v-if="hasUnsavedConnectionSettings" class="mobile-save-bar"><span>{{ advancedSettingsDirty ? '高级连接参数已修改，请保存后应用' : serviceRunning ? '认证服务正在运行，设置将在下次认证应用' : '设置正在实时保存' }}</span><MiuixButton v-if="advancedSettingsDirty || serviceRunning" type="primary" :disabled="settingsLocked" @click="save">保存设置</MiuixButton></div>

    <main>
      <section v-if="page === 0" class="overview" aria-label="网络概览">
        <MiuixCard class="connection-card">
          <div class="connection-main"><div class="status-icon" :class="{ online: isOnline, authenticating: !!phase }" aria-hidden="true"><MiuixProgressIndicator v-if="phase" type="infinite" :size="25" color="currentColor" /><MiuixIcon v-else :icon="Link" weight="demibold" :size="25" /></div><div class="connection-copy"><div class="status-line"><h2>{{ phase || title }}</h2><span v-if="saved.credential_store === 'memory'" class="privacy-tag">仅一次会话</span></div><p class="status-message" role="status">{{ phase ? '请稍候，等待认证系统返回结果' : snapshot.message }}</p><p v-if="staleNotice" class="status-stale">{{ staleNotice }}</p></div></div>
          <div class="connection-actions"><MiuixButton type="primary" :disabled="locked || primaryActionUnavailable" @click="primaryAction">{{ primaryLabel }}</MiuixButton><MiuixIconButton class="shutdown-icon" :disabled="locked" aria-label="退出并停止后台服务" title="退出并停止后台服务" @click="close"><MiuixIcon :icon="Close" :size="18" /></MiuixIconButton><MiuixButton class="auth-site-icon" :disabled="locked" aria-label="打开认证后台" title="打开认证后台" @click="openSite"><MiuixIcon :icon="Forward" :size="18" /></MiuixButton></div>
        </MiuixCard>
        <div class="traffic-grid" aria-label="后台计费流量">
          <MiuixCard class="metric"><span class="metric-label">↓ 累计下载</span><strong>{{ !saved.traffic_enabled ? '已关闭' : selected ? formatBytes(selected.acctoutputoctets) : '未选择会话' }}</strong><span class="metric-note">{{ !saved.traffic_enabled ? '设置中开启后台流量统计' : selected ? '所选后台会话' : '认证后需选择一个会话' }}</span></MiuixCard>
          <MiuixCard class="metric"><span class="metric-label">↑ 累计上传</span><strong>{{ !saved.traffic_enabled ? '已关闭' : selected ? formatBytes(selected.acctinputoctets) : '未选择会话' }}</strong><span class="metric-note">{{ !saved.traffic_enabled ? '设置中开启后台流量统计' : selected ? '所选后台会话' : '认证后需选择一个会话' }}</span></MiuixCard>
          <MiuixCard class="metric"><span class="metric-label">↓ 区间下载速率</span><strong :class="{ waiting: !saved.traffic_enabled || rate?.download_bps == null }">{{ !saved.traffic_enabled ? '已关闭' : selected ? formatRate(rate?.download_bps) : '未选择会话' }}</strong><span class="metric-note">{{ !saved.traffic_enabled ? '设置中开启后台流量统计' : !selected ? '认证后需选择一个会话' : rate?.sample_seconds ? `最近 ${rate.sample_seconds} 秒平均` : '等待后台计费更新' }}</span></MiuixCard>
          <MiuixCard class="metric"><span class="metric-label">↑ 区间上传速率</span><strong :class="{ waiting: !saved.traffic_enabled || rate?.upload_bps == null }">{{ !saved.traffic_enabled ? '已关闭' : selected ? formatRate(rate?.upload_bps) : '未选择会话' }}</strong><span class="metric-note">{{ !saved.traffic_enabled ? '设置中开启后台流量统计' : selected ? '按后台计费时间计算' : '认证后需选择一个会话' }}</span></MiuixCard>
        </div>
        <div class="account-grid" aria-label="账号、设备与网络检测">
          <MiuixCard class="metric"><span class="metric-label">套餐</span><strong :class="{ waiting: !account?.bandwidth && !account?.unpurchased }">{{ accountPlan }}</strong><span class="metric-note">{{ accountPlanNote }}</span></MiuixCard>
          <MiuixCard class="metric"><span class="metric-label">过期时间</span><strong :class="{ waiting: !account?.expires_on && !account?.unpurchased }">{{ account?.expires_on || '—' }}</strong><span class="metric-note">{{ accountExpiryNote }}</span></MiuixCard>
          <MiuixCard class="metric"><span class="metric-label">设备数量</span><strong :class="{ waiting: !snapshot.sessions.length }">{{ deviceCount }}</strong><span class="metric-note">{{ deviceNote }}</span></MiuixCard>
          <MiuixCard class="metric clickable" role="button" tabindex="0" :aria-busy="diagnosing" :aria-label="`外网延迟：${diagnosing ? '正在检测' : diagnoseStatus.value}，点击检测一次连通性`" @click="diagnose" @keydown.enter.prevent="diagnose" @keydown.space.prevent="diagnose"><span class="metric-label">外网延迟</span><strong :class="{ waiting: diagnoseStatus.waiting }">{{ diagnosing ? '检测中' : diagnoseStatus.value }}</strong><span class="metric-note">{{ diagnosing ? '正在检测认证服务器与外网' : diagnoseStatus.note }}</span></MiuixCard>
        </div>
        <!-- 清除本地会话挪到刷新旁边，只留图标：鼠标驻留由 title 给出说明，点击即清除（无二次确认）。 -->
        <div v-if="saved.show_sessions || needsSelection" class="section-heading"><h3>管理会话 <span class="count">{{ snapshot.sessions.length }}</span></h3><div class="row-actions"><MiuixIconButton class="backend-login-icon" :disabled="locked" aria-label="登录后台或重新绑定会话" title="登录后台或重新绑定会话" @click="connect(true)"><MiuixIcon :icon="SearchDevice" :size="18" /></MiuixIconButton><MiuixIconButton class="clear-session-icon" :disabled="locked" aria-label="清除本地会话" title="清除本地会话" @click="forget"><MiuixIcon :icon="Clear" :size="18" /></MiuixIconButton><MiuixIconButton class="refresh-icon" :disabled="locked || !snapshot.authenticated" aria-label="刷新会话" title="刷新会话" @click="refresh"><MiuixIcon :icon="Refresh" :size="18" /></MiuixIconButton></div></div>
        <!-- 认证成功但没有绑定会话时，区分「有多条需要用户选择」与「后台没有返回记录」；
             空列表不是要求用户选择不存在的会话，也不能据此断言设备已经离线。 -->
        <p v-if="needsSelection" class="inline-note">{{ emptySessionNotice }}</p>
        <MiuixCard v-if="saved.show_sessions || needsSelection" class="session-list">
          <div v-if="!snapshot.sessions.length" class="empty-state"><strong>{{ emptySessionTitle }}</strong><span>{{ emptySessionDescription }}</span><MiuixButton v-if="!snapshot.authenticated" :disabled="locked" @click="page = 1">填写登录信息</MiuixButton><MiuixButton v-else :disabled="locked" @click="refresh">刷新会话</MiuixButton></div>
          <!-- 会话卡片：一行两张，只有一张时占满整行（见 compact.css 的 :only-child 规则）。
               选中态由 miuix 主题色填充表达，取代了原来的 radio 圆点和“已选择”角标；
               若觉得圆点更直观，可换回 label.session-row + input[type=radio]（旧结构见 0.4.11）。 -->
          <div v-else class="session-grid">
            <MiuixCard v-for="row in snapshot.sessions" :key="row.radacctid" class="session-card" :class="{ selected: row.radacctid === snapshot.selected_id }" press-feedback="sink" show-indication role="button" tabindex="0" :aria-pressed="row.radacctid === snapshot.selected_id" :aria-label="`选择会话 ${row.radacctid}`" @click="pickSession(row.radacctid)" @keydown.enter.prevent="pickSession(row.radacctid)" @keydown.space.prevent="pickSession(row.radacctid)"><div class="session-identity"><strong>{{ mask(row.username) }}</strong><span>{{ row.framedipaddress || 'IP 未上报' }} · #{{ row.radacctid }}</span></div><span class="session-duration">{{ formatDuration(row.acctsessiontime) }}</span></MiuixCard>
          </div>
        </MiuixCard>
        <!-- 开启会话管理后，会话列表的空状态里已经有「填写登录信息」入口，
             右下角这个「登录设置」重复，未登录时不再显示。 -->
        <div class="overview-footer"><span v-if="demo">模拟数据 · 不连接校园网</span><div class="row-actions"><MiuixButton v-if="demo" :disabled="locked || !snapshot.sessions.length" @click="simulateUpdate">模拟流量更新</MiuixButton><MiuixButton v-if="!snapshot.authenticated && !saved.show_sessions" :disabled="locked" @click="page = 1">登录设置</MiuixButton></div></div>
      </section>

      <section v-else-if="page === 1" class="settings-page" aria-label="偏好设置">
        <p v-if="settingsLocked && !busy" class="inline-note">连接与账号设置需先结束本地会话后才能修改。</p>
        <h3 class="group-heading">登录项</h3>
        <MiuixCard>
          <form class="credential-fields" autocomplete="off" @submit.prevent="connect(false)"><label class="field">账号<input v-model="username" :disabled="locked" autocomplete="off" placeholder="校园网账号" spellcheck="false"></label><label class="field">密码<input v-model="password" :disabled="locked" type="password" autocomplete="new-password" placeholder="仅当前会话使用"><button type="submit" class="sr-only" :disabled="locked" tabindex="-1">上线</button></label></form>
          <MiuixDropdownPreference v-model="credentialStoreIndex" title="会话账户保存方式" summary="默认使用系统凭据，更安全" :items="credentialStoreItems" :disabled="settingsLocked" />
          <p v-if="draft.credential_store === 'file'" class="security-note">配置文件会以明文保存密码，仅建议用于测试或系统没有可用凭据库的设备。</p>
          <p v-if="draft.credential_store === 'memory'" class="security-note">仅一次会话不会保存密码：密码只留在后台进程内存中，daemon 退出或清除会话后即丢失，不会写入配置文件或系统密钥库；掉线重拨与后台服务选项不受影响。</p>
        </MiuixCard>
        <h3 class="group-heading">认证</h3>
        <MiuixCard>
          <div class="interface-picker"><div class="interface-picker-heading"><span>使用所选网卡的 IPv4 和 MAC 生成 Portal 参数</span><MiuixButton :disabled="!ready || preferencesBusy || demo" @click="refreshInterfaces">刷新</MiuixButton></div><MiuixDropdownPreference v-model="interfaceIndex" title="认证网卡" :summary="interfaceSummary" :items="interfaceItems" :disabled="settingsLocked" /></div>
          <MiuixSwitchPreference v-model="draft.bypass_proxy" title="绕过程序代理" summary="直连认证服务器；TUN / VPN 路由仍由系统决定" :disabled="settingsLocked" />
          <MiuixSwitchPreference v-model="draft.probe_enabled" title="认证失败后自动探测" summary="默认先按 DGCU-Net-Portal 模板提交，模板失败后再探测公共 HTTP 地址" :disabled="settingsLocked" />
          <MiuixSwitchPreference v-model="draft.campus_network_detection" title="网络环境识别" summary="识别校园网/校外，离开校园网后降频至 60 秒并禁止自动重拨；关闭后恢复旧版行为" :disabled="settingsLocked" />
          <MiuixDropdownPreference v-model="reconnectIndex" title="掉线重拨" summary="每 5 秒检测一次；连续 3 次检测不到会话后按所选模式重连，失败按 30 秒起退避" :items="reconnectItems" :disabled="settingsLocked" />
          <MiuixDropdownPreference v-model="jitterIndex" title="轮询频率抖动" summary="分别给 5 秒掉线检测和 1 分钟后台刷新增加时间抖动，可降低风控特征" :items="jitterItems" :disabled="settingsLocked" />
        </MiuixCard>
        <h3 class="group-heading">系统</h3>
        <MiuixCard>
          <MiuixDropdownPreference v-model="runModeIndex" title="运行方式" :summary="runModeSummary" :items="runModeItems" :disabled="settingsLocked" />
          <MiuixSwitchPreference v-model="draft.service_enabled" title="写入用户后台服务" summary="当前用户登录系统时启动 portal-cli daemon" :disabled="settingsLocked" />
        </MiuixCard>
        <h3 class="group-heading">界面</h3>
        <MiuixCard>
          <MiuixDropdownPreference v-model="themeIndex" title="显示模式" summary="默认跟随系统外观" :items="themeItems" :disabled="!ready || preferencesBusy" />
          <MiuixSwitchPreference :model-value="saved.show_sessions" title="管理会话" summary="在网络页显示会话列表和管理操作，默认隐藏" :disabled="!ready || preferencesBusy" @update:model-value="updatePreferences({ show_sessions: $event })" />
          <MiuixSwitchPreference v-model="refreshEnabled" title="后台刷新" summary="按服务端约 1 分钟的周期读取会话；抖动由认证中的轮询频率设置控制" :disabled="!ready || preferencesBusy" />
          <MiuixSwitchPreference :model-value="saved.traffic_enabled" title="后台流量统计" summary="默认关闭；开启后计算后台累计字节的区间速率" :disabled="!ready || preferencesBusy" @update:model-value="updatePreferences({ traffic_enabled: $event })" />
          <MiuixSwitchPreference :model-value="saved.log_enabled" title="开启日志" summary="只在内存保留最近 300 条脱敏事件，默认关闭" :disabled="!ready || preferencesBusy" @update:model-value="updatePreferences({ log_enabled: $event })" />
          <button v-if="saved.log_enabled" class="log-entry preference-action" :disabled="!ready || preferencesBusy" @click="openLogs"><span><strong>查看 portal-cli 日志</strong><small>{{ demo ? '演示模式显示模拟事件' : '来自 portal-cli daemon 的统一日志' }}</small></span><span aria-hidden="true">›</span></button>
        </MiuixCard>
        <h3 class="group-heading">高级</h3>
        <details class="advanced-settings"><summary>连接地址和探测参数</summary><MiuixCard class="advanced-fields"><label class="field">HTTP 探测地址<input v-model="draft.probe_url" :disabled="settingsLocked" spellcheck="false"></label><label class="field">认证后台<input v-model="draft.auth_url" :disabled="settingsLocked" spellcheck="false"></label><label class="field">认证服务器<input v-model="draft.server" :disabled="settingsLocked" spellcheck="false"></label><label class="field">Portal URL（可选）<input v-model="portalUrl" :disabled="locked" autocomplete="off" spellcheck="false" placeholder="留空使用 DGCU 模板，或粘贴当前网络的认证网址"></label><label class="field">paip（Portal 参数）<input v-model="draft.paip" :disabled="settingsLocked" spellcheck="false" placeholder="172.18.100.61"></label><label class="field">basip 覆盖值（可选）<input v-model="draft.basip" :disabled="settingsLocked" spellcheck="false" placeholder="留空使用认证页返回值"></label><p class="advanced-note">paip 默认是 172.18.100.61（实际 Portal 网关），会写入 Portal URL 查询参数；认证服务器与后台仍在 172.18.100.65。basip 默认留空，程序会使用认证入口表单返回的隐藏值；只有填写覆盖值时才替换服务器返回值。两者都必须是 IP 地址。</p></MiuixCard></details>
      </section>

      <section v-else class="about-page" aria-label="关于">
        <!-- 品牌区上下堆叠、水平居中；留白与垂直位置全部由 .about-brand 自己的 flex 承担
             （上方留白多于下方），模板里不再额外包一层容器。 -->
        <header class="about-brand"><img :src="appIcon" alt="小薇" class="about-logo"><h2>DGCU-Net-Portal</h2><p>v{{ version }} · {{ demo ? '演示模式' : '正式版' }}</p></header>
        <MiuixCard class="about-card">
          <!-- 更新提示：进入本页自动查一次 GitHub Releases。检测中沿用状态卡的 miuix 无限转圈；
               左侧图标固定是 Update，不再随检测结果换成 Refresh；右侧按钮固定是「刷新」，一按就重新查
               （绕开一分钟复用，否则刚自动查完时按了没反应）。检测失败时点图标、点整行都能原地重试；
               发现新版本时点整行只打开 Release 页面，下载与安装由用户自己选渠道。 -->
          <MiuixBasicComponent class="update-entry" :class="{ 'update-entry--available': updatePhase === 'available' }" :title="updateTitle" :summary="updateSummary" :summary-color="updatePhase === 'error' ? 'var(--m-color-error)' : undefined" :clickable="updatePhase === 'available' || updatePhase === 'error'" @click="updateAction">
            <template #start><span v-if="updatePhase === 'checking'" class="update-spinner"><MiuixProgressIndicator type="infinite" :size="20" color="currentColor" /></span><button v-else-if="updatePhase === 'error'" class="update-retry" type="button" title="重试检测更新" aria-label="重试检测更新" @click.stop="checkUpdate(true)"><MiuixIcon class="about-entry-icon" :icon="Update" :size="20" /></button><MiuixIcon v-else class="about-entry-icon" :icon="Update" :size="20" /></template>
            <template #end><MiuixButton class="update-button" :type="updatePhase === 'available' ? 'primary' : undefined" :disabled="updatePhase === 'checking'" @click.stop="checkUpdate(true)"><MiuixIcon :icon="Refresh" :size="16" /><span>刷新</span></MiuixButton></template>
          </MiuixBasicComponent>
          <!-- 箭头行用 miuix 自己的 ArrowPreference：箭头图标、点击反馈、禁用配色都由组件给出。
               行之间不加分隔线，miuix 的列表本来就是靠行间距＋圆角卡片分组的。 -->
          <MiuixArrowPreference title="GitHub 仓库" summary="miaoermua/DGCU-Net-Portal" :disabled="locked" @click="openRepository"><template #start><svg class="about-entry-icon github-entry-icon" aria-hidden="true" viewBox="0 0 24 24"><path d="M12 2.5a9.5 9.5 0 0 0-3 18.52c.47.09.64-.2.64-.45v-1.6c-2.6.57-3.15-1.1-3.15-1.1-.43-1.1-1.05-1.4-1.05-1.4-.86-.59.07-.58.07-.58.95.07 1.45.98 1.45.98.85 1.45 2.23 1.03 2.78.79.09-.62.33-1.03.6-1.27-2.08-.24-4.27-1.04-4.27-4.63 0-1.02.36-1.85.98-2.5-.1-.24-.42-1.2.09-2.48 0 0 .8-.25 2.62.96a9.1 9.1 0 0 1 4.77 0c1.82-1.21 2.62-.96 2.62-.96.51 1.28.19 2.24.09 2.48.61.65.98 1.48.98 2.5 0 3.6-2.2 4.39-4.28 4.63.34.29.64.84.64 1.7v2.48c0 .25.17.54.65.45A9.5 9.5 0 0 0 12 2.5Z"/></svg></template></MiuixArrowPreference>
          <MiuixArrowPreference title="开源软件声明" :disabled="locked" @click="licensesOpen = true"><template #start><MiuixIcon class="about-entry-icon" :icon="File" :size="20" /></template></MiuixArrowPreference>
        </MiuixCard>
      </section>
    </main>
    <dialog ref="dialog" class="confirm-dialog" aria-labelledby="dialog-title" @cancel.prevent="answer(false)"><template v-if="confirmation"><h2 id="dialog-title">{{ confirmation.title }}</h2><p>{{ confirmation.text }}</p><div class="dialog-actions"><MiuixButton @click="answer(false)">取消</MiuixButton><MiuixButton type="primary" @click="answer(true)">{{ confirmation.label }}</MiuixButton></div></template></dialog>
    <dialog ref="logDialog" class="logs-dialog" aria-labelledby="logs-title" @cancel.prevent="logsOpen = false"><div class="logs-heading"><h2 id="logs-title">portal-cli 日志 <span v-if="demo" class="mode-badge">模拟</span></h2><MiuixIconButton class="dialog-icon-button" aria-label="关闭日志" title="关闭日志" @click="logsOpen = false"><MiuixIcon :icon="Close" :size="18" /></MiuixIconButton></div><p class="dialog-caption">{{ demo ? '仅为 Demo 操作生成的模拟事件。' : '当前 GUI 进程与 CLI 共用认证核心的日志。' }}</p><div ref="logsBody" class="logs-body" role="log" aria-label="客户端日志" aria-live="off" @scroll.passive="onLogsScroll"><p v-if="!logEntries.length" class="logs-empty">暂无日志，开启后执行认证操作即可查看。</p><div v-for="entry in logEntries" :key="entry.sequence" class="log-line" :data-sequence="entry.sequence"><time>{{ logTime(entry.timestamp_ms) }}</time><span class="log-level" :class="entry.level">{{ entry.level.toUpperCase() }}</span><span class="log-text"><code>{{ entry.code }}</code><span>{{ entry.message }}</span></span></div></div><div class="logs-footer"><span>{{ logEntries.length }} / 300 条</span><MiuixIconButton class="dialog-icon-button" aria-label="清空日志" title="清空日志" @click="clearLogs"><MiuixIcon :icon="Clear" :size="18" /></MiuixIconButton></div></dialog>
    <dialog ref="sessionDialog" class="confirm-dialog session-picker" aria-labelledby="picker-title" @cancel.prevent="sessionPickerOpen = false"><h2 id="picker-title">选择要下线的会话</h2><p>无法唯一确定本次连接，请选择目标；不会自动下线其他设备。</p><div class="picker-list"><button v-for="row in snapshot.sessions" :key="row.radacctid" class="picker-session" :disabled="locked" @click="selectForDisconnect(row.radacctid)"><strong>会话 {{ row.radacctid }}</strong><span>{{ row.framedipaddress || 'IP 未上报' }} · {{ mask(row.username) }}</span></button><p v-if="!snapshot.sessions.length">暂无可选会话，请打开认证后台确认远端状态。</p></div><div class="dialog-actions"><MiuixButton @click="sessionPickerOpen = false">取消</MiuixButton><MiuixButton v-if="!snapshot.sessions.length" @click="openSite">认证后台</MiuixButton></div></dialog>
    <dialog ref="licenseDialog" class="logs-dialog license-dialog" aria-labelledby="licenses-title" @cancel.prevent="licensesOpen = false"><div class="logs-heading"><h2 id="licenses-title">开源软件声明</h2><MiuixIconButton class="dialog-icon-button" aria-label="关闭开源软件声明" title="关闭开源软件声明" @click="licensesOpen = false"><MiuixIcon :icon="Close" :size="18" /></MiuixIconButton></div><MiuixCard class="license-notice-card"><span class="license-notice-icon"><MiuixIcon :icon="Info" :size="20" /></span><div class="license-notice-copy"><strong>自由软件 · GPL 3.0-only</strong><p>{{ licenseNotice }}</p></div></MiuixCard><div class="license-groups"><section v-for="group in licenseGroups" :key="group.title" class="license-group"><h3>{{ group.title }}</h3><MiuixCard class="license-group-card"><MiuixArrowPreference v-for="entry in group.entries" :key="entry.name" :title="entry.name" :summary="entry.summary" :disabled="locked" @click="openUrl(entry.url)"><template #end><span class="license-tag">{{ entry.license }}</span></template></MiuixArrowPreference></MiuixCard></section></div></dialog>
    <MiuixSnackbarHost />
  </div>
  </MotionConfig>
</template>
