# 开发者文档

> 对应版本：0.5.20。运行、配置与构建说明。
> 协议事实与抓包依据见[校园网认证协议分析](./campus-network-auth.md)，代码如何实现这些协议（含状态、错误、时序常量与算法）见[校园网认证协议实现](./protocol-implementation.md)。

DGCU 校园网客户端。当前工作区只保留两个 Rust package：

```text
portal-cli   engine、daemon、IPC 和 CLI 命令
portal-gui   配置界面、托盘、日志和 daemon 控制器
```

认证、网络健康、Portal/Unify、代拨、会话和重试代码都在 `portal-cli` 的 library 中，`portal-cli` 二进制把它作为同一 package 的 engine 使用。GUI 通过本地 IPC 连接 `portal-cli run --daemon`，不直接调用认证逻辑；文件级职责见[协议实现·代码地图](./protocol-implementation.md#一代码地图)。

## CLI 命令

所有需要 daemon 的命令都通过 `portal-cli.sock` 转发，CLI 自己不做认证：

在 OpenWrt 上安装、写配置与排障的操作流程见 [portal-cli 使用指南](./portal-cli.md)，本节只列命令与参数事实。

```bash
cargo run -p portal-cli -- run --daemon
cargo run -p portal-cli -- up
cargo run -p portal-cli -- down <session-id>
cargo run -p portal-cli -- status
cargo run -p portal-cli -- sessions
cargo run -p portal-cli -- config show
cargo run -p portal-cli -- config set interface en0
cargo run -p portal-cli -- config set paip 172.18.100.61
cargo run -p portal-cli -- config set basip 192.0.2.10
# 恢复为使用认证表单返回值
cargo run -p portal-cli -- config set basip auto
cargo run -p portal-cli -- config set refresh 1m
cargo run -p portal-cli -- config set auto-redial new
cargo run -p portal-cli -- config set jitter low
cargo run -p portal-cli -- config set traffic off
cargo run -p portal-cli -- config set portal-probe off
cargo run -p portal-cli -- config set proxy bypass
cargo run -p portal-cli -- config account
cargo run -p portal-cli -- logs
cargo run -p portal-cli -- diagnose interfaces
cargo run -p portal-cli -- service enable
```

密码不通过命令行参数传递。`up` 与 `config account` 在终端交互输入，密码走 `rpassword` 隐藏输入（`crates/portal-cli/src/bin/portal-cli.rs` 的 `credentials()`）；`up` 通过本地 IPC 把交互输入交给 daemon，`config account` 会把账号写进设置并强制 `credential_store=system`、密码存进系统凭据库（同文件的 `apply_account()`）。

`config set` 支持的键与取值（`bin/portal-cli.rs:94-149`）：

| 键 | 取值 |
|---|---|
| `interface` | 网卡名，空字符串表示自动选择 |
| `paip` | IP 地址 |
| `basip` | IP 地址，或 `auto`（等价于留空） |
| `refresh` | `1m`、`60s`、`off` |
| `jitter` | `low`、`medium`、`high`、`off` |
| `portal-probe` | `on`、`off` |
| `proxy` | `bypass`、`system` |
| `auto-redial` | `off`、`new`、`terminate` |
| `traffic` | `on`、`off` |

`config set` 与 `config account` 在配置**保存成功之后**会向运行中的 daemon 发一次 `Reload`（`bin/portal-cli.rs` 的 `reload_daemon()`），三种结果分开处理：daemon 确认加载时静默通过；明确拒绝时提示原因；未运行或连不上时提示"将在下次启动时生效"。保存本身失败则直接报错，不会误报重新加载。

`config account` 还要写系统凭据库，两步是独立的：配置已落盘后，即使密码保存失败也会照常 Reload（否则 daemon 会继续用旧账号配置）。凭据失败时命令以失败退出，并在提示里同时给出凭据错误和 Reload 结果（`account_outcome()`）。

### 目前未接入的命令

这些子命令存在但会直接返回错误，不要写进脚本：

| 命令 | 实际行为 |
|---|---|
| `run`（不带 `--daemon`） | 报错“请使用 portal-cli run --daemon”（`bin/portal-cli.rs:163`） |
| `logs --clear` | 报错“日志清理由 GUI 配置完成后执行”；`--follow` 被解析但忽略（`bin/portal-cli.rs:213-216`） |
| `config get <key>` | 与 `config show` 行为相同，都打印整份配置（`bin/portal-cli.rs:225-227`） |
| `config reset` | 报错“配置重置需要明确指定配置文件路径”（`bin/portal-cli.rs:241`） |
| `diagnose backend`/`portal`/`probe`/`routes`/`request` | 报错“该诊断命令尚未接入 daemon 请求链”；只有 `interfaces` 与 `config` 有实现（`bin/portal-cli.rs:275-290`） |

## 配置文件

设置是单个 JSON 文件，路径由 `ProjectDirs::from("net", "dgcu", "portal").config_dir()` 加 `settings.json` 决定（`crates/portal-cli/src/settings.rs:166-170`）。`directories` 在各平台只取其中一部分字段，因此三平台的目录名并不一致：

| 平台 | `settings.json` |
|---|---|
| Linux | `$XDG_CONFIG_HOME/portal/settings.json`，通常 `~/.config/portal/settings.json` |
| macOS | `~/Library/Application Support/net.dgcu.portal/settings.json` |
| Windows | `%APPDATA%\dgcu\portal\config\settings.json` |

写入是原子的：先写同目录的 `settings.tmp` 再 `rename`，unix 下文件权限 `0600`（`settings.rs:230-250`）。明文凭据文件是同目录下的 `credentials`（`settings.rs:258-260`）。

字段与默认值（`settings.rs:114-165`）：

| 字段 | 默认值 | 说明 |
|---|---|---|
| `server` | `http://172.18.100.65/lfradius/` | LFRadius 自助后台 / Portal 服务器地址（`lib.rs:21`）；必须是 http(s)、不含凭据、query 与 fragment（`lib.rs:250-272`） |
| `auth_url` | `{server}web/admin/login` | 只用于界面上的“打开认证网站”，认证流程不读它（`usePortal.ts:226`、`crates/portal-gui/src/main.rs:342-348`） |
| `probe_url` | `http://captive.apple.com/hotspot-detect.html` | 公共探测的起点，另有两个内置备用探测地址 |
| `paip` | `172.18.100.61` | 实际 Portal（Panabit 网关）地址，写进入口 URL 查询参数；必须是合法 IP（`cmcc.rs:11`、`settings.rs`）。旧配置里的 `172.18.100.65` 会在加载时自动迁移到新默认值，其他自定义值原样保留。 |
| `basip` | 空 | 空表示沿用认证表单返回的隐藏值；填写后才覆盖，必须是合法 IP（`settings.rs:195-199`） |
| `probe_enabled` | `true` | 只在 DGCU 模板表单不可用时才回退公共探测 |
| `refresh_policy` | `one_minute` | `one_minute` / `disabled`（`settings.rs:31-37`） |
| `poll_jitter` | `low` | `low` ±5% / `medium` ±10% / `high` ±20% / `disabled` 0%；旧配置的 `enabled` 会被读成 `low`（`settings.rs:39-48`、`settings.rs:88-96`） |
| `traffic_enabled` | `false` | 关闭时清空速率基线（`controller/session.rs` 的 `update_rates()`） |
| `interface_name` | 空 | 空表示自动选第一个非 internal、同时有 IPv4 与 MAC 的网卡（`network.rs:120-128`） |
| `bypass_proxy` | `true` | 为 `true` 时 HTTP 客户端 `no_proxy()`（`lib.rs:334-336`） |
| `credential_store` | `system` | `system` / `file` / `memory`（`settings.rs:50-57`） |
| `reconnect_mode` | `disabled` | `disabled` / `new_session` / `terminate_and_reconnect`（`settings.rs:59-66`） |
| `run_mode` | `lightweight` | `standard` / `tray_startup` / `lightweight`（`settings.rs:69-79`） |
| `service_enabled` | `false` | 是否写入登录启动任务 |
| `username` | 空 | `memory` 模式下保存前会被清空（`settings.rs:203-205`） |
| `show_sessions`、`log_enabled` | `false`、`false` | 界面偏好 |
| `theme_mode` | `system` | `system` / `light` / `dark`（`settings.rs:12-19`） |

0.4.7 及以前的配置只有 `tray_startup` 布尔值；缺 `run_mode` 字段时按旧值升级，`true` 对应 `tray_startup`，避免老配置被默认值悄悄换成另一种退出行为（`settings.rs` 的 `from_bytes`）。0.5.19 及以前把 `paip` 默认成后台地址 `172.18.100.65`；加载旧配置时若 `paip` 正好是这个历史默认值，会自动迁移到实际 Portal 网关 `172.18.100.61`，用户自定义的其他地址不会被覆盖。迁移结果按正常流程落盘，不会每次启动重复迁移。

## 认证行为

留空 Portal URL 时，daemon 先按 DGCU CMCC 模板构造 `main/nasid/4/` 入口，读取表单并执行 Unify 认证。模板失败且 `probe_enabled` 开启时，才回退到公共 HTTP 探测。Portal 参数使用所选网卡当前 IPv4/MAC，`paip` 默认是实际 Portal 网关 `172.18.100.61`（自助后台与 `server` / `auth_url` 仍在 `172.18.100.65`），可按学校修改；`basip` 默认留空并使用认证表单返回值，填写后才覆盖该返回值。后台接口使用 LFRadius `home.php` API。三条入口来源与探测链的约束见[协议实现·第三节](./protocol-implementation.md#三portal-入口从哪里来)。

默认轮询策略：

```text
refresh_policy  = one_minute   # 后台流量结算周期，约 1 分钟一次（不单独发请求）
reconnect_mode  = disabled     # 掉线重拨，开启后每 5 秒检测一次
traffic_enabled = false        # 后台流量速率
poll_jitter     = low          # ±5%，同时作用于上面两个间隔与重拨退避
```

GUI 桌面配置可以开启后台流量展示；OpenWrt/无 GUI 运行默认不计算流量。会话数据的常规采集只有一个来源：5 秒 worker 每轮请求一次 `/sessions`，同一次响应同时供会话监测与流量统计使用。`refresh_policy` 控制的是流量结算周期（约 1 分钟），它不再单独发起请求，关闭后只是停止自动结算速率，会话监测不受影响。掉线重拨独立按 5 秒检测。掉线重拨模式可以选择禁用、新建后上线或终止后重上。会话监测挂在 5 秒 worker 上，与是否开启重拨无关：重拨关闭或暂停时仍会每 5 秒检查所选会话是否还在后台列表里，并按证据分级提示“会话丢失”或“疑似被挤下线”。认证设置中的轮询频率抖动可以选择低（±5%）、中（±10%）、高（±20%）或禁用（0%），作用于 5 秒会话采集、1 分钟流量结算，重拨退避也使用该等级。两个周期由 daemon 的两个 worker 驱动（采集与结算），时序常量与退避算法见[协议实现·第八节](./protocol-implementation.md#八掉线检测重拨与网络自愈)。

轮询抖动也可以通过 CLI 设置：

```bash
portal-cli config set jitter low
portal-cli config set jitter medium
portal-cli config set jitter high
portal-cli config set jitter off
```

自动重连模式可以选择：

```bash
portal-cli config set auto-redial off
portal-cli config set auto-redial new
portal-cli config set auto-redial terminate
```

daemon 的本地 IPC 使用 `portal-cli.sock`。GUI 首次需要认证时会启动 daemon；如果启用了用户级后台服务，GUI 会先请求 launchd/systemd 启动并等待 IPC 就绪，服务管理器未能实际拉起 daemon 时会自动退回启动同包内的 `portal-cli run --daemon`。GUI 关闭后 daemon 仍继续运行。端点被占用时的让位/接管规则见[协议实现·第十节](./protocol-implementation.md#十ipc-与-daemon)。

## GUI

```bash
pnpm --dir crates/portal-gui/frontend install --frozen
pnpm --dir crates/portal-gui/frontend test
pnpm --dir crates/portal-gui/frontend build
cargo run -p portal-gui
```

前端只有 8 个源文件、没有组件目录：三个页面（网络、设置、关于）都在 `App.vue` 里，状态与动作集中在 `usePortal.ts`，类型在 `types.ts`，另有 `licenses.ts`、`compact.css`、`main.ts`、`miuix-icons.d.ts` 与 `usePortal.test.ts`。

`crates/portal-gui/src/main.rs:509-528` 注册的 Tauri 命令共 18 个：

```text
initial          connect         refresh          snapshot
diagnose         select_session  disconnect       forget
read_logs        clear_logs      list_interfaces  save_preferences
save_settings    open_auth_site  open_repository  open_external
check_update     exit_app
```

除 `list_interfaces`（直接调 `portal_cli::network::list()`）与 `save_settings`/`save_preferences`（直接读写配置文件）外，其余都经 IPC 转发给 daemon。`save_settings` 与 `save_preferences` 保存后都会发 `Request::Reload`，让 daemon 重新加载设置并让已建立的连接跟着变。`check_update` 只比对 GitHub Releases 上的版本号并打开 Releases 页面，不下载也不安装（`crates/portal-gui/src/update.rs`）。

GUI 负责账号、网卡、刷新、流量展示、日志查看、托盘和桌面服务配置。设置里的“运行方式”决定界面进程的启动与关闭行为：

| `run_mode` | 启动 | 关闭窗口 |
|---|---|---|
| `standard`（常规） | 显示窗口 | 收进托盘常驻 |
| `tray_startup`（托盘启动） | 隐藏窗口 | 收进托盘常驻 |
| `lightweight`（轻量模式，默认） | 显示窗口 | 直接退出 GUI 并释放托盘，只留独立的后台服务 |

daemon 是独立进程、认证不受影响，任何模式下都不会因为关掉窗口而中断。运行方式每次关闭窗口时重读设置，保存后即时生效、无需重启（`main.rs:497-508`）；保存时若运行方式变了会重建托盘菜单，免得切到轻量模式后仍留着重复项（`main.rs:334-340`）。关窗后的去向由纯函数 `close_action` 决定（`main.rs:388-393`），只有 `lightweight` 退进程，其余收进托盘。

收进托盘时 macOS 上会一并撤掉 Dock 图标（`main.rs:401-412`）：程序还在跑但没有可见界面，Dock 里挂个点不动的图标只会让人以为卡住；托盘图标不受影响，两者是两套机制。托盘唤回窗口时先把 Dock 图标放回去再显示窗口（`main.rs:416-427`），顺序反了 macOS 会把刚显示的窗口当成后台应用的一部分。非 macOS 平台没有 Dock，`set_dock_visible` 是空操作。`tray_startup` 启动时窗口就是隐藏的，因此启动即撤掉 Dock 图标（`main.rs:487-492`）。

托盘菜单固定三项：“打开主窗口”“进入轻量模式”“退出服务”；`lightweight` 下“进入轻量模式”与关窗重复，菜单中不展示该项（`main.rs:22-35`）。“进入轻量模式”只调用 `app.exit(0)` 结束 GUI 进程，daemon 与认证不受影响，且不会写回 `run_mode`——托盘的一次点击不改变用户保存的运行方式（`main.rs:473-475`）；只有“退出服务”会发 `Request::Shutdown`、按需停止登录启动任务，并由前端确认后再退（`main.rs:369-376`、`main.rs:473-482`）。确认框在前端，所以“退出服务”必须先把窗口唤回再发事件——收在托盘里、或 `tray_startup` 启动时窗口是隐藏的，只发事件会让用户点了菜单却看不到任何反应。左键单击托盘图标唤回主窗口、右键弹出菜单；Linux 的 appindicator 不支持这个区分，按桌面环境原生行为处理（`main.rs:458-469`）。唤回窗口时除了 `show()` 还会 `unminimize()`：最小化状态下 `show()` 只恢复可见性，窗口仍缩在程序坞/任务栏里，看起来同样像没反应。

轻量模式关掉窗口后留下的后台 `portal-cli daemon` 常驻内存约 3.7M；带 Tauri 与 WebView2 的界面进程约 80M，只在界面打开时存在。

日志弹窗（设置 → 界面 → 开启日志后的「查看 portal-cli 日志」）按 `sequence` 升序排列，最新一条在底部。弹窗默认吸附在底部跟随新日志；用户滚轮离开底部后停在原处，之后每秒刷新按视口顶部那条日志的 `sequence` 回填滚动位置；只有这条锚点被 300 条上限回收了，才重新吸附到底（`App.vue` 的 `onLogsScroll` 与对 `logEntries` 的监听）。`.logs-body` 上设了 `overflow-anchor: none`，否则浏览器的滚动锚定会和这套手动定位打架。

账户保存方式有三种：系统凭证、配置文件明文、仅一次会话。默认使用系统凭证；配置文件明文只建议用于测试或没有可用系统凭据库的设备；仅一次会话只在 daemon 进程内存中使用密码，不写入配置文件或系统密钥库，daemon 退出、手动下线或清除会话后即释放。三者的落地位置与释放路径见[协议实现·第九节](./protocol-implementation.md#九凭据)。

保存方式与“掉线重拨”“后台服务”是彼此独立的设置：仅一次会话同样可以启用重连，重拨所需的凭据只在进程内保留，进程结束后自然消失；也允许写入后台服务，但 daemon 在登录系统时没有可读的密码，需要用户在 GUI 中登录一次。只有显式释放路径（手动下线、清除会话/Forget、停止后台服务、daemon 退出）会丢弃进程内凭据；关闭重连时也不会保留没有用途的重连凭据。自动重拨仍按“每 5 秒检测一次、连续 3 次缺失后触发、失败从 30 秒起指数退避、认证被拒则暂停”执行；这些时长含抖动，验收应依赖自动化测试验证状态转换，不要用固定的 15 秒作为手工验收期限。

## 后台服务

`service` 只安装**当前用户**的登录启动任务，永不安装 root 或系统级服务（`crates/portal-cli/src/service.rs:1`）。三平台都是启动 `portal-cli run --daemon`：

| 平台 | 位置与标识 | 说明 |
|---|---|---|
| macOS | `~/Library/LaunchAgents/net.dgcu.portal.plist`，`Label=net.dgcu.portal` | `RunAtLoad=true`、**没有** `KeepAlive`；任务已加载时 `load -w` 是空操作并且退出码仍为 0，所以判定成功还要看 stderr 里有没有 “Load failed”，`start` 走 `launchctl start <Label>`（`service.rs:41-132`） |
| Linux | `~/.config/systemd/user/dgcu-portal.service` | `After=`/`WantedBy=graphical-session.target`，`systemctl --user daemon-reload` + `enable`（`service.rs:133-158`） |
| Windows | 计划任务 `DGCU-Portal`，`schtasks /Create /F /SC ONLOGON /RL LIMITED` | 见下（`service.rs:175-347`） |

Windows 的 `ONLOGON` 触发器写在系统任务库里，普通权限调用 `schtasks` 一定被拒。创建与删除都先按当前权限试一次，被拒再通过 `powershell Start-Process -Verb RunAs` 提权重跑（提权创建的任务所有者是 Administrators，普通令牌里该组只用于拒绝，所以删除同样需要提权）；任务不存在时删除视为成功，便于反复开关；`/End` 不弹 UAC，退出 GUI 时静默结束。提权在 UAC 弹窗中选择“是”才会执行，取消会返回退出码 1223 并提示“未获得管理员授权”。

`enable` 之前会校验可执行文件确实存在，且路径不含换行与引号（`service.rs:26-33`）。OpenWrt 上 `service enable/start/stop` 一律拒绝，改用 procd：脚本位于 `packaging/openwrt/etc/init.d/portal-cli`，安装后使用

```bash
/etc/init.d/portal-cli enable
/etc/init.d/portal-cli start
/etc/init.d/portal-cli stop
```

OpenWrt 使用 `portal-cli run --daemon`，由 procd 负责拉起和停止；桌面系统服务也只启动 `portal-cli run --daemon`。

## 构建

```bash
pnpm --dir crates/portal-gui/frontend build
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo build --release -p portal-cli -p portal-gui --features portal-gui/custom-protocol --locked
python3 scripts/package_macos.py --output target/packages
python3 scripts/package_windows.py --arch x86_64 --output target/packages
python3 scripts/package_linux.py --format deb --arch x86_64 --output target/packages
python3 scripts/package_linux.py --format rpm --arch x86_64 --output target/packages
```

macOS 包中包含：

```text
DGCU-Net-Portal.app
portal-cli
```

GUI 在运行时会沿自身可执行文件的祖先目录查找同包内的 `portal-cli`（`crates/portal-gui/src/main.rs:47-57`），因此打包必须让两者处于同一目录或父子目录关系。

## Windows 安装器

`scripts/package_windows.py` 调用 `makensis` 编译 `packaging/windows/installer.nsi`，产出 `DGCU-Net-Portal-<version>-windows-<arch>-setup.exe`。NSIS 由 runner 自带（`windows-2022` 与 `windows-11-arm` 都是 3.10），CI 不额外安装；本机编译需要 `brew install nsis` 或 `choco install nsis`，或用 `--makensis` 指定路径。

安装器是**当前用户级**的，不提权：装到 `%LOCALAPPDATA%\Programs\DGCU-Net-Portal`，注册表写 `HKCU`，与后台服务「当前用户登录启动任务」的权限层级一致（`crates/portal-cli/src/service.rs:192` 的 `TASK`）。装完在「应用和功能」里可见，可静默卸载（`uninstall.exe /S`）。

页面顺序：欢迎 → 许可协议（`MUI_PAGE_LICENSE`，内容就是随包分发的 `LICENSE` 正文，编译时嵌入；静默安装跳过）→ 组件 → 目录 → 安装 → 完成。

完成页带一个**默认勾选**的「启动 DGCU-Net-Portal」复选框（`installer.nsi` 的 `MUI_FINISHPAGE_RUN` / `MUI_FINISHPAGE_RUN_TEXT`）：勾选时点「完成」会用 `Exec` 拉起 `$INSTDIR\portal-gui.exe`。`Exec` 只创建进程就返回，界面进程常驻不会把安装器挂在这里。不定义 `MUI_FINISHPAGE_NOAUTOCLOSE`，装完直接跳到完成页、点「完成」即退出，不停在安装日志页；卸载页仍保留 `MUI_UNFINISHPAGE_NOAUTOCLOSE`，卸载后仍可查看日志。

快捷方式：开始菜单建一个 `DGCU-Net-Portal` 文件夹，内含程序与卸载两项（必装）；桌面快捷方式**默认勾选，但用户仍可在组件页取消**。NSIS 没有「默认勾选的可选项」这种语法——`Section` 是必选（复选框被禁用、改不了），`Section /o` 是可选但默认不勾，所以默认值放在文件末尾的 `.onInit` 里用 `SelectSection` 主动设置（必须写在 Section 定义之后，它用的是 Section 索引）。卸载时四样一起清掉：桌面快捷方式、开始菜单的程序与卸载两项、以及空出来的程序文件夹。

升级时靠 `InstallDirRegKey` 读回上次的安装位置（`packaging/windows/installer.nsi` 写入 `HKCU\Software\DGCU\DGCU-Net-Portal` 的 `InstallLocation`），不需要用户重选目录。

覆盖文件前会先关闭正在运行的进程：`FileInUse` 用 Restart Manager 判断「谁持有这个文件」，比按镜像名 `taskkill` 更准，没有窗口的 `portal-cli daemon` 也能识别；确认后由 `RestartManager_ShutdownFile` 强制关闭。静默安装（`/S`）跳过确认直接关。

卸载会删除 `DGCU-Portal` 登录启动任务（`crates/portal-cli/src/service.rs:192`），否则任务指向的 exe 被删后每次登录都会报错；该任务可能建在系统任务库里、普通权限删不掉，被拒时会再请求一次提权。设置与凭据**不**由卸载器删除。

WebView2 运行时是 Tauri 界面的前提。安装器只检测并提示（读 `EdgeUpdate\Clients` 的 `pv`），不静默下载执行别的程序；缺失时提示用户去官方页面安装。

高分屏：脚本声明 `ManifestDPIAware true` + `ManifestDPIAwareness "PerMonitorV2,System"`，否则 Windows 会把整个向导当位图拉伸、中文发虚。`PerMonitorV2` 要 Win10 1703+，更老的系统按列表里的 `System` 回落；`ManifestDPIAwareness` 需要 NSIS 3.03+（runner 的 3.10 满足）。本安装器没有自定义位图，所以不会踩 NSIS 用最近邻缩放位图导致糊图的老问题。

**`installer.nsi` 必须存成 UTF-8 with BOM。** NSIS 3 判断脚本编码**只看 BOM**：没有 BOM 时按系统 ANSI 代码页解码。macOS/Linux 的 locale 是 UTF-8，本地编译碰巧正确；Windows runner 是 CP1252，脚本里的中文会被当成单字节读入，安装器的组件名、运行中提示全变成 `ç¨‹åºæ–‡ä»¶` 那种乱码，而且**编译不报错**——只能在装的时候看出来。`package_windows.py` 构建前会检查 BOM，缺失直接失败并说明原因，因为这种回归在本机 macOS 上完全无法复现。NSIS 自带语言文件（按钮、页面标题）不受影响，它们的编码由 NSIS 自己管。

## Linux 发行版包

`scripts/package_linux.py --format deb|rpm` 只做安装布局，**不重新编译**：复用 `linux` job 产出的 `linux-bin-<arch>`，摆进 FHS 目录再压成发行版格式，和 Arch 那套 `PKGBUILD` 同构。CI 里 `linuxpkgs` 的每条矩阵腿产出该架构的 deb 与 rpm；x86_64 那条腿顺带跑 Arch（`if: matrix.arch == 'x86_64'`），因为 Arch Linux ARM 是另一个发行版，源与包都不同，不能拿 aarch64 的二进制塞进 x86_64 的 `PKGBUILD`。

Arch 的 `makepkg` 必须跑在 Arch 自己的 rootfs 里（Ubuntu 上没有 `pacman` 与 `base-devel`），所以它用 `docker run archlinux:latest`，而不是把整个 job 换成容器 runner —— 换容器 runner 会让 apt 装 `rpm` 那步失效。三种包的产物都进同一个 `linux-pkg-<arch>` artifact，上传步骤带 `if: always()`：某一步失败时已经打好的包不会跟着白扔。

架构：`linux` 与 `linuxpkgs` 都跑 `x86_64` 与 `aarch64` 两条腿。arm64 用的是 GitHub 原生的 `ubuntu-24.04-arm` runner，**不交叉编译** —— Tauri 的 AppImage 依赖 linuxdeploy，而它不支持交叉编译（linuxdeploy#258），arm 包只能在 arm 机器上出。该 runner 仅对**公开仓库**免费提供，私有仓库会直接失败。

同样的原因，AppImage 的 glibc 底线由构建机决定：现在两条腿都建在 24.04 上，产出的 AppImage 需要 glibc 2.39，老发行版跑不起来。真要照顾老系统，得把基线降到 Ubuntu 22.04（`ubuntu-22.04` / `ubuntu-22.04-arm`）。

安装布局（与 `packaging/arch/PKGBUILD` 一致）：`/usr/bin/portal-gui`、`/usr/bin/portal-cli`、`/usr/share/applications/dgcu-portal.desktop`、`/usr/share/icons/hicolor/256x256/apps/portal-gui.png`、`/usr/share/licenses/dgcu-net-portal/LICENSE`。desktop 文件在 `packaging/linux/`，三个发行版共用一份。

AppImage 是唯一由 tauri bundler 拼装的产物，它的内容不受上面几个脚本控制。bundler 默认只带 GUI 主程序，daemon 必须显式声明成 `externalBin`（`crates/portal-gui/tauri.appimage.conf.json`），否则包内根本没有 `portal-cli`，用户一启动就会看到「找不到同包内的 portal-cli daemon」。CI 的做法是先把 `target/release/portal-cli` 复制成 `crates/portal-gui/binaries/portal-cli-<目标三元组>`（这个目录已 gitignore），bundler 打包时去掉三元组后缀放进 `usr/bin`，正好落在 GUI「沿自身可执行文件目录向上找同包 daemon」的搜索路径上。打完还会检查 AppDir 里确实存在 `usr/bin/portal-cli`，缺了直接让这一步失败，而不是等用户装上才发现。本地要打 AppImage 也得先放好这个带后缀的文件，再执行 `tauri build --config tauri.appimage.conf.json`。

deb 由 Python 直接拼 ar 归档（`debian-binary` / `control.tar.gz` / `data.tar.gz`），**不依赖 `dpkg-deb`**，因此在 macOS 上也能构建与验证。rpm 需要 PATH 里有 `rpmbuild`（Ubuntu 上 `apt install rpm`）。

rpm 的 `%files` 与 `%install` 必须一起改：文件清单里声明了、`%install` 却没装进 buildroot 的路径，rpmbuild 要等到最后打包阶段才报 `File not found`，一次 CI 就白跑。`package_linux.py` 在调用 `rpmbuild` 之前会先解析 spec 比对两段（只认整行就是段标记的行，注释里的字样不算），不一致就直接退出并指出缺哪一条——因此在没有 `rpmbuild` 的机器上也能验证 spec 自洽。

依赖声明要照顾发行版差异，这是手写包最容易翻车的地方：

- deb 的 `Depends` 里 GTK3 写成 `libgtk-3-0 | libgtk-3-0t64`：Ubuntu 24.04 做了时间戳转换，写死 `libgtk-3-0` 会装不上（`packaging/debian/control`）。
- rpm 用 rich dependency 兜住 Fedora 与 openSUSE 的不同命名，例如 `(webkit2gtk4.1 or libwebkit2gtk-4_1-0)`；同时 `AutoReqProv: no`，避免在 Ubuntu 上扫描出目标机器并不存在的 soname（`packaging/rpm/dgcu-net-portal.spec`）。

两种包的 tar/ar 条目都固定 uid、gid 与 mtime，同样的输入连打两次哈希一致。

版本号以 `Cargo.toml` 的 workspace `version` 为准，`crates/portal-gui/tauri.conf.json` 与 `crates/portal-gui/frontend/package.json` 需要同步；`scripts/package_macos.py`、`scripts/package_portable.py`、`scripts/package_windows.py` 与 `scripts/package_linux.py` 从 `tauri.conf.json` 读取版本，`.github/workflows/build.yml` 同样按它生成产物名并回填 `packaging/arch/PKGBUILD` 的 `pkgver`。

## Release 说明

`scripts/release_notes.py` 扫 `release/` 目录生成「快捷下载」表，由 `release` job 在发布前调用。链接用**当前 tag** 拼（`releases/download/<tag>/<文件名>`），不用 `latest`：资产名里带版本号，用 `latest` 会让下载链接和页面上的版本对不上。

因为要跑仓库里的这个脚本，`release` job **必须 `checkout`**。它以前只做「下载 artifact + 发 Release」，工作区是空的，加这一步时漏了 checkout 就会直接报找不到脚本文件（0.5.15 就这么挂的）。

传给 `softprops/action-gh-release` 时用 `body_path` 加 `generate_release_notes: true`，官方行为是把 body **拼在**自动生成的更新说明前面，所以表格在上、提交历史在下，两者都保留。

**校验和只有 `SHA256SUMS.txt` 一个文件**。`scripts/package_*.py` 不再为每个产物输出同名 `.sha256`：那只是 Release 汇总前的中间物，逐份留着会让资产列表长一倍，手工上传时也很容易被一起带上去（0.5.16 的 Release 里就有 5 个多余的 `.sha256`）。release job 汇总时用 `find` 枚举 `release/` 全部文件生成清单，因此清单始终覆盖实际存在的每个产物；那行 `rm -f -- *.sha256` 只是兜底，防止旧 artifact 或手工放的校验文件混进去。

表格只列 `RULES` 里认得的文件名，认不出的一律跳过 —— 某个产物没打出来时，说明里不会出现指向不存在文件的死链。新增产物格式时在 `RULES` 里加一条即可。这里的「便携版」指 Linux 的 AppImage（单文件直接运行）。

`SKIP` 里的文件仍会上传到 Release，只是不进表格，需要的人仍能在资产列表里找到：

- `-windows-aarch64-setup.exe`、`-windows-aarch64.zip`：Windows on ARM 用的人少，列出来只是多两行。
- `-linux-aarch64.AppImage`：同上，arm 桌面本来就少，表里只留 x86_64 的便携版。
- `-macos-x86_64.dmg`：Apple Silicon 占绝大多数，表里并列两行只会让人多犹豫一次。
- `-linux-*.tar.gz`、`*.deb`、`*.rpm`：同类已由 AppImage 与 Arch 包覆盖，全列出来表格会长一倍。
