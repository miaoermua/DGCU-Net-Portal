use crate::{DEFAULT_SERVER, validate_url};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    net::IpAddr,
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use zeroize::Zeroizing;

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct UiPreferences {
    pub show_sessions: bool,
    pub log_enabled: bool,
    pub theme_mode: ThemeMode,
    pub refresh_policy: RefreshPolicy,
    pub traffic_enabled: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefreshPolicy {
    #[default]
    OneMinute,
    Disabled,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PollJitter {
    #[default]
    #[serde(alias = "enabled")]
    Low,
    Medium,
    High,
    Disabled,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialStore {
    #[default]
    System,
    File,
    Memory,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReconnectMode {
    #[default]
    Disabled,
    NewSession,
    TerminateAndReconnect,
}

/// 界面进程的启动与关闭方式，取代 0.4.7 及以前那个只管"启动时隐藏"的 tray_startup 开关。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunMode {
    /// 启动显示窗口；关闭后收进托盘常驻。
    Standard,
    /// 启动时隐藏窗口；关闭后收进托盘常驻。
    TrayStartup,
    /// 启动显示窗口；关闭即释放界面与托盘，只留独立的后台服务。
    #[default]
    Lightweight,
}
impl RefreshPolicy {
    pub fn next_delay(self, jitter: PollJitter) -> Option<Duration> {
        match self {
            Self::OneMinute => Some(jitter.apply(Duration::from_secs(60))),
            Self::Disabled => None,
        }
    }
}
impl PollJitter {
    pub const fn percent(self) -> u64 {
        match self {
            Self::Low => 5,
            Self::Medium => 10,
            Self::High => 20,
            Self::Disabled => 0,
        }
    }
    pub fn apply(self, base: Duration) -> Duration {
        let percent = self.percent();
        if percent == 0 {
            return base;
        }
        let base_ms = base.as_millis();
        let span = (base_ms * u128::from(percent) / 100).max(1);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .subsec_nanos();
        let offset = u128::from(nanos) % (span * 2 + 1);
        let result = base_ms + offset - span;
        Duration::from_millis(result.min(u128::from(u64::MAX)) as u64)
    }
}

/// Default for the campus network-detection toggle.
///
/// Enabled by default: the bundled CIDR (`10.90.0.0/16`) has been verified
/// against a live campus Wi-Fi connection, and the Unknown state is
/// conservative (no auto-redial, normal polling), so a wrong classification
/// degrades to the legacy behaviour rather than a wrong redial.
fn default_campus_network_detection() -> bool {
    true
}

/// Default campus subnets. Narrow on purpose: only the /16 holding the
/// bundled Portal address, never the whole RFC1918 `172.16.0.0/12` range.
fn default_campus_cidrs() -> Vec<String> {
    crate::network::campus::DEFAULT_CAMPUS_CIDRS
        .iter()
        .map(|value| (*value).to_string())
        .collect()
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub server: String,
    pub auth_url: String,
    pub probe_url: String,
    /// Master switch for network-environment detection, low-frequency
    /// probing and off-campus re-dial protection. When false the client runs
    /// with the legacy fixed-cadence behaviour.
    #[serde(default = "default_campus_network_detection")]
    pub campus_network_detection: bool,
    /// Campus IPv4 subnets in CIDR notation. Invalid entries are ignored by
    /// the detector rather than failing the whole environment check.
    #[serde(default = "default_campus_cidrs")]
    pub campus_cidrs: Vec<String>,
    #[serde(default = "default_paip")]
    pub paip: String,
    pub basip: String,
    /// Try public captive-check discovery only after the DGCU template fails.
    pub probe_enabled: bool,
    pub refresh_policy: RefreshPolicy,
    pub poll_jitter: PollJitter,
    pub traffic_enabled: bool,
    /// Name of the interface whose IPv4/MAC are sent to the Portal gateway.
    /// Empty means automatic selection of the first active non-loopback one.
    pub interface_name: String,
    pub bypass_proxy: bool,
    pub credential_store: CredentialStore,
    pub reconnect_mode: ReconnectMode,
    pub run_mode: RunMode,
    pub service_enabled: bool,
    pub username: String,
    pub show_sessions: bool,
    pub log_enabled: bool,
    pub theme_mode: ThemeMode,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            server: DEFAULT_SERVER.into(),
            auth_url: format!("{DEFAULT_SERVER}web/admin/login"),
            probe_url: "http://captive.apple.com/hotspot-detect.html".into(),
            campus_network_detection: default_campus_network_detection(),
            campus_cidrs: default_campus_cidrs(),
            paip: default_paip(),
            basip: String::new(),
            probe_enabled: true,
            refresh_policy: RefreshPolicy::OneMinute,
            poll_jitter: PollJitter::Low,
            traffic_enabled: false,
            interface_name: String::new(),
            bypass_proxy: true,
            credential_store: CredentialStore::System,
            reconnect_mode: ReconnectMode::Disabled,
            run_mode: RunMode::Lightweight,
            service_enabled: false,
            username: String::new(),
            show_sessions: false,
            log_enabled: false,
            theme_mode: ThemeMode::System,
        }
    }
}
pub fn config_path() -> Result<PathBuf, String> {
    ProjectDirs::from("net", "dgcu", "portal")
        .map(|d| d.config_dir().join("settings.json"))
        .ok_or("无法定位用户配置目录".into())
}
impl Settings {
    pub fn ui_preferences(&self) -> UiPreferences {
        UiPreferences {
            show_sessions: self.show_sessions,
            log_enabled: self.log_enabled,
            theme_mode: self.theme_mode,
            refresh_policy: self.refresh_policy,
            traffic_enabled: self.traffic_enabled,
        }
    }
    pub fn set_ui_preferences(&mut self, value: &UiPreferences) {
        self.show_sessions = value.show_sessions;
        self.log_enabled = value.log_enabled;
        self.theme_mode = value.theme_mode;
        self.refresh_policy = value.refresh_policy;
        self.traffic_enabled = value.traffic_enabled;
    }
    pub fn normalize(&mut self) -> Result<(), String> {
        for value in [&self.server, &self.auth_url, &self.probe_url] {
            validate_url(value).map_err(|e| e.to_string())?;
        }
        self.paip
            .parse::<IpAddr>()
            .map_err(|_| "paip 必须是有效的 IP 地址".to_string())?;
        if !self.basip.is_empty() {
            self.basip
                .parse::<IpAddr>()
                .map_err(|_| "basip 覆盖值必须是有效的 IP 地址".to_string())?;
        }
        // 仅内存模式只描述密码放在哪里，不该连带改掉用户选择的掉线重拨与
        // 后台服务：凭据在 daemon 存活期间仍可用于重拨，重启后自然消失。
        // 用户名继续按既有设计不落盘。
        if self.credential_store == CredentialStore::Memory {
            self.username.clear();
        }
        Ok(())
    }
    pub fn load() -> Self {
        config_path()
            .ok()
            .and_then(|p| fs::read(p).ok())
            .map(|bytes| Self::from_bytes(&bytes))
            .unwrap_or_default()
    }
    fn from_bytes(bytes: &[u8]) -> Self {
        let Ok(mut value) = serde_json::from_slice::<Self>(bytes) else {
            return Self::default();
        };
        // 0.4.7 及以前只有 tray_startup 布尔、没有 run_mode；缺字段时按旧值升级，
        // 免得老配置被默认值悄悄换成另一种退出行为。
        if let Ok(raw) = serde_json::from_slice::<serde_json::Value>(bytes)
            && raw.get("run_mode").is_none()
            && raw.get("tray_startup").and_then(serde_json::Value::as_bool) == Some(true)
        {
            value.run_mode = RunMode::TrayStartup;
        }
        // 0.5.19 及以前把 paip 默认成 LFRadius 后台地址（172.18.100.65）；
        // 实际 Portal 网关是 172.18.100.61。只迁移那个历史默认值，用户自定义的
        // 其他地址原样保留；缺 paip 的配置已由 serde(default) 取新默认值。
        if value.paip == LEGACY_PAIP {
            value.paip = default_paip();
        }
        value
    }
    pub fn save(&self) -> Result<(), String> {
        let mut value = self.clone();
        value.normalize()?;
        let path = config_path()?;
        fs::create_dir_all(path.parent().unwrap()).map_err(|_| "无法创建配置目录")?;
        let temp = path.with_extension("tmp");
        let bytes = serde_json::to_vec_pretty(&value).map_err(|_| "无法序列化设置")?;
        use std::io::Write;
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp).map_err(|_| "无法写入设置")?;
        file.write_all(&bytes).map_err(|_| "无法写入设置")?;
        file.sync_all().map_err(|_| "无法同步设置")?;
        fs::rename(&temp, &path).map_err(|_| "无法替换设置")?;
        Ok(())
    }
}
/// 0.5.19 及以前写进配置文件的历史默认 paip；只迁移这个精确值。
const LEGACY_PAIP: &str = "172.18.100.65";

fn default_paip() -> String {
    crate::cmcc::PORTAL_PAIP.into()
}
fn entry() -> Result<keyring::Entry, String> {
    keyring::Entry::new("net.dgcu.portal", "saved-account").map_err(|_| "无法访问系统凭据库".into())
}
fn password_path() -> Result<PathBuf, String> {
    config_path().map(|path| path.with_file_name("credentials"))
}
pub fn save_password(password: &str) -> Result<(), String> {
    entry()?
        .set_password(password)
        .map_err(|_| "无法保存到系统凭据库".into())
}
pub fn password() -> Result<Zeroizing<String>, String> {
    entry()?
        .get_password()
        .map(Zeroizing::new)
        .map_err(|_| "没有保存的密码或凭据库不可用".into())
}
pub fn save_file_password(password: &str) -> Result<(), String> {
    let path = password_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|_| "无法创建凭据目录")?;
    }
    use std::io::Write;
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|_| "无法写入明文凭据文件")?;
    file.write_all(password.as_bytes())
        .map_err(|_| "无法写入明文凭据文件")?;
    file.sync_all().map_err(|_| "无法同步明文凭据文件".into())
}
pub fn file_password() -> Result<Zeroizing<String>, String> {
    let bytes = fs::read(password_path()?).map_err(|_| "没有保存的明文凭据")?;
    String::from_utf8(bytes)
        .map(Zeroizing::new)
        .map_err(|_| "明文凭据文件编码无效".into())
}
pub fn forget_password() -> Result<(), String> {
    let _ = fs::remove_file(password_path()?);
    match entry()?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(_) => Err("无法删除系统凭据；请在系统凭据库中手动移除".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn old_settings_default_to_hidden_management_and_system_theme() {
        let settings: Settings =
            serde_json::from_str(r#"{"server":"http://example.test/lfradius/"}"#).unwrap();
        assert!(!settings.show_sessions);
        assert!(!settings.log_enabled);
        assert!(matches!(settings.theme_mode, ThemeMode::System));
    }
    #[test]
    fn legacy_tray_startup_migrates_to_run_mode() {
        // 旧配置里 tray_startup=true 对应"启动隐藏、关闭后常驻托盘"。
        let on = Settings::from_bytes(br#"{"tray_startup":true}"#);
        assert_eq!(on.run_mode, RunMode::TrayStartup);
        // 旧配置里 false 对应"启动显示、关闭即退"，也就是现在的轻量模式。
        let off = Settings::from_bytes(br#"{"tray_startup":false}"#);
        assert_eq!(off.run_mode, RunMode::Lightweight);
    }
    #[test]
    fn explicit_run_mode_wins_over_legacy_flag() {
        let settings = Settings::from_bytes(br#"{"run_mode":"standard","tray_startup":true}"#);
        assert_eq!(settings.run_mode, RunMode::Standard);
    }
    #[test]
    fn fresh_settings_default_to_lightweight() {
        assert_eq!(Settings::default().run_mode, RunMode::Lightweight);
    }

    #[test]
    fn legacy_paip_migrates_to_portal_gateway() {
        // 0.5.19 及以前写进配置的后台地址，加载时换成实际 Portal 网关。
        let settings = Settings::from_bytes(br#"{"paip":"172.18.100.65"}"#);
        assert_eq!(settings.paip, "172.18.100.61");
        // 迁移后的值再次加载不应变化，避免每次启动都改一遍再落盘。
        let saved = serde_json::to_vec(&settings).unwrap();
        assert_eq!(Settings::from_bytes(&saved).paip, "172.18.100.61");
    }

    #[test]
    fn missing_paip_uses_new_default() {
        let settings = Settings::from_bytes(br#"{"probe_enabled":false}"#);
        assert_eq!(settings.paip, crate::cmcc::PORTAL_PAIP);
        assert_eq!(settings.paip, "172.18.100.61");
    }

    #[test]
    fn custom_paip_is_preserved() {
        for custom in ["192.0.2.66", "172.18.100.250", "10.0.0.1"] {
            let bytes = format!(r#"{{"paip":"{custom}"}}"#);
            assert_eq!(Settings::from_bytes(bytes.as_bytes()).paip, custom);
        }
    }

    #[test]
    fn paip_migration_keeps_other_fields() {
        let settings = Settings::from_bytes(
            br#"{"paip":"172.18.100.65","server":"http://example.test/lfradius/","username":"test-user","refresh_policy":"disabled","basip":"192.0.2.10","tray_startup":true}"#,
        );
        assert_eq!(settings.paip, "172.18.100.61");
        assert_eq!(settings.server, "http://example.test/lfradius/");
        assert_eq!(settings.username, "test-user");
        assert_eq!(settings.refresh_policy, RefreshPolicy::Disabled);
        assert_eq!(settings.basip, "192.0.2.10");
        assert_eq!(settings.run_mode, RunMode::TrayStartup);
    }
    #[test]
    fn legacy_settings_default_campus_detection_to_enabled() {
        // An old config has neither field. The feature ships enabled by
        // default; its Unknown state is conservative enough that a wrong
        // classification only suppresses auto-redial, never forces one.
        let settings: Settings =
            serde_json::from_str(r#"{"server":"http://example.test/lfradius/"}"#).unwrap();
        assert!(settings.campus_network_detection);
        assert_eq!(settings.campus_cidrs, default_campus_cidrs());
        assert!(
            default_campus_cidrs()
                .iter()
                .any(|cidr| cidr == "10.90.0.0/16")
        );
    }

    #[test]
    fn campus_detection_roundtrips_both_ways() {
        for enabled in [true, false] {
            let settings = Settings {
                campus_network_detection: enabled,
                campus_cidrs: vec!["10.0.0.0/8".into(), "172.18.0.0/16".into()],
                ..Default::default()
            };
            let decoded: Settings =
                serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
            assert_eq!(decoded.campus_network_detection, enabled);
            assert_eq!(decoded.campus_cidrs, settings.campus_cidrs);
        }
    }

    #[test]
    fn changing_display_preferences_does_not_change_authentication_options() {
        let mut settings = Settings {
            username: "test-user".into(),
            credential_store: CredentialStore::System,
            ..Default::default()
        };
        settings.set_ui_preferences(&UiPreferences {
            show_sessions: true,
            log_enabled: true,
            theme_mode: ThemeMode::Dark,
            refresh_policy: RefreshPolicy::OneMinute,
            traffic_enabled: true,
        });
        assert_eq!(settings.username, "test-user");
        assert_eq!(settings.credential_store, CredentialStore::System);
        assert!(settings.show_sessions && settings.log_enabled);
        assert_eq!(settings.refresh_policy, RefreshPolicy::OneMinute);
        assert!(settings.traffic_enabled);
        let decoded: Settings =
            serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert!(matches!(decoded.theme_mode, ThemeMode::Dark));
    }

    #[test]
    fn refresh_policy_and_jitter_have_expected_delays() {
        let delay = RefreshPolicy::OneMinute
            .next_delay(PollJitter::Low)
            .unwrap();
        assert!((57_000..=63_000).contains(&delay.as_millis()));
        let high = PollJitter::High.apply(Duration::from_secs(5));
        assert!((4_000..=6_000).contains(&high.as_millis()));
        assert_eq!(
            RefreshPolicy::OneMinute
                .next_delay(PollJitter::Disabled)
                .unwrap(),
            Duration::from_secs(60)
        );
        assert_eq!(RefreshPolicy::Disabled.next_delay(PollJitter::Low), None);
    }

    /// 5 秒采集周期叠加抖动后的真实边界。
    ///
    /// `PollJitter::apply` 是**对称**抖动：`base + offset - span`，`offset` 落在
    /// `0..=2*span`，所以结果在 `base ± span` 之间，会比 5 秒略短（low 档最坏
    /// 4.75 秒）。这是改造前就有的行为，第一阶段统一采集时原样保留，不改成
    /// 单向正向偏移——那会同时改变重连退避与 60 秒结算的实际间隔。
    #[test]
    fn five_second_collect_cadence_stays_within_jitter_bounds() {
        for _ in 0..100 {
            let low = PollJitter::Low.apply(Duration::from_secs(5)).as_millis();
            assert!((4_750..=5_250).contains(&low), "low 抖动越界：{low}");
        }
        assert_eq!(
            PollJitter::Disabled.apply(Duration::from_secs(5)),
            Duration::from_secs(5)
        );
    }
}
