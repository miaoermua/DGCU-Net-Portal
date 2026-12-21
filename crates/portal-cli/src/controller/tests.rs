use super::reconnect::ReconnectCheckpoint;
use super::*;
use crate::network::campus::NetworkState;
use crate::tests::{Mock, row, session_json, session_json_counters};
use std::time::Instant;

/// 让构造出来的缺失证据刚好满足 12 秒时间门槛。
fn confirmed_missing_since() -> Option<Instant> {
    Some(Instant::now() - MISSING_CONFIRM_DURATION)
}

#[test]
fn collect_interval_only_backs_off_when_confirmed_off_campus() {
    use crate::network::campus::{LOW_FREQUENCY_INTERVAL, NetworkState};

    let mut c = Controller::default();
    // 默认开关已打开，但初始 Unknown 状态保持 5 秒，避免启动期间停摆。
    assert_eq!(c.collect_interval(), std::time::Duration::from_secs(5));
    // 开关关闭：即使状态是 OutOfNetwork 也维持旧周期。
    c.network_state = NetworkState::OutOfNetwork;
    c.settings.campus_network_detection = false;
    assert_eq!(c.collect_interval(), std::time::Duration::from_secs(5));
    // 开关打开且确认离校：降到 60 秒。
    c.settings.campus_network_detection = true;
    assert_eq!(c.collect_interval(), LOW_FREQUENCY_INTERVAL);
    // Unknown 保持原周期，避免网络切换瞬间停掉采集。
    c.network_state = NetworkState::Unknown;
    assert_eq!(c.collect_interval(), std::time::Duration::from_secs(5));
}

#[test]
fn binds_unique_session_after_accounting_delay() {
    let mut c = Controller {
        awaiting_session: Some(["old".to_owned()].into_iter().collect()),
        rows: vec![row("old", 60, 0, 0)],
        ..Default::default()
    };
    c.bind_new_session();
    assert!(c.selected.is_none());
    assert!(c.awaiting_session.is_some());
    c.rows.push(row("new", 1, 0, 0));
    c.bind_new_session();
    assert_eq!(c.selected.as_deref(), Some("new"));
    assert!(c.awaiting_session.is_none());
}
#[test]
fn multiple_new_sessions_require_explicit_selection() {
    let mut c = Controller {
        awaiting_session: Some(HashSet::new()),
        rows: vec![row("a", 1, 0, 0), row("b", 1, 0, 0)],
        ..Default::default()
    };
    c.bind_new_session();
    assert!(c.selected.is_none());
    assert!(c.awaiting_session.is_none());
}
fn context(ipv4: &str) -> network::NetworkContext {
    network::NetworkContext {
        interface_name: "en0".into(),
        ipv4: ipv4.into(),
        mac: "02:00:00:00:00:01".into(),
    }
}
/// 合盖唤醒后网卡地址变了：client 必须按新地址重建，且不丢后台 Cookie。
/// 这是这次"日志疯狂刷 network.error"故障的核心回归测试。
#[tokio::test]
async fn changed_interface_address_rebuilds_client_without_relogin() {
    let mock = crate::tests::Mock::new("direct");
    let mut c = Controller::default();
    let client = PortalClient::new(&mock.base).unwrap();
    client.login("test-user", "test-password").await.unwrap();
    c.api = Some(client);
    c.bound_network = Some(context("192.0.2.1"));
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = calls.clone();
    c.resolve_network = Arc::new(move |_| {
        counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(Some(context("127.0.0.1")))
    });
    // 一次采集：解析到新地址后，请求要按新地址重发，而不是继续用旧绑定。
    let ticket = c.begin_collect().expect("需要后台客户端");
    let result = Controller::collect(&ticket).await;
    assert!(result.rebound, "地址变了就必须重建客户端");
    c.finish_session_collect(ticket, result, |_| {}).await;
    assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1);
    let api = c.api.as_ref().unwrap();
    assert_eq!(
        api.bound_address(),
        Some(IpAddr::from([127, 0, 0, 1])),
        "应按新地址重新绑定"
    );
    // Cookie 还在，所以不需要重新登录就能继续查询。
    assert!(api.sessions().await.is_ok());
    // 地址没再变化就不该反复重建。
    let ticket = c.begin_collect().expect("需要后台客户端");
    let result = Controller::collect(&ticket).await;
    c.finish_session_collect(ticket, result, |_| {}).await;
    assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 2);
}
/// 网卡地址与后台会话的对应关系决定「自动选中本机会话」。
///
/// 同一 IP 上有两条会话时代码不能替用户挑，必须留空等手动选：挑错就等于
/// 把别人的设备下线或流量算到自己头上。
#[test]
fn local_session_binding_needs_an_unambiguous_ip_match() {
    // `tests::row` 造出的会话都带 IP 192.0.2.2，网卡上下文要对上才能匹配。
    let network = context("192.0.2.2");
    let rows = vec![crate::tests::row("a", 1, 0, 0)];
    assert_eq!(
        Controller::unique_local_session(&rows, Some(&network)),
        Some("a".into())
    );
    // 没有网卡上下文时无从判断，一律不自动绑定。
    assert_eq!(Controller::unique_local_session(&rows, None), None);
    // IP 对不上时不绑定。
    assert_eq!(
        Controller::unique_local_session(&rows, Some(&context("192.0.2.99"))),
        None
    );
    // 同一 IP 出现两条：不猜。
    let ambiguous = vec![
        crate::tests::row("a", 1, 0, 0),
        crate::tests::row("b", 1, 0, 0),
    ];
    assert_eq!(
        Controller::unique_local_session(&ambiguous, Some(&network)),
        None
    );
}
/// 连不上 portal 服务器时，文案要指出「不在校园网」和「服务器离线」这两个方向。
///
/// 后台与 Portal 都在校园内网地址上，这两种情况占绝大多数；只说「请检查网络」
/// 会让用户无从下手，所以这句是防呆设计的一部分，锁住以免被改回含糊的说法。
#[test]
fn unreachable_portal_names_the_two_likely_causes() {
    use crate::NetworkFault;
    for fault in [
        NetworkFault::Connect,
        NetworkFault::Timeout,
        NetworkFault::Other,
    ] {
        let message = AppError::Network(fault).to_string();
        assert!(message.contains("校园网"), "{message}");
        assert!(message.contains("离线"), "{message}");
    }
}
/// 轮询失败要能区分"环境暂时不可用"和"认证被拒"。
#[test]
fn classifies_poll_failures_for_automatic_recovery() {
    use crate::NetworkFault;
    assert!(Controller::recoverable_poll_error(&AppError::Network(
        NetworkFault::Connect
    )));
    assert!(Controller::recoverable_poll_error(&AppError::Rejected));
    assert!(!Controller::recoverable_poll_error(&AppError::InvalidUrl));
    assert!(Controller::retryable_connection_error(
        &AppError::NetworkInterface("no interface".into())
    ));
    assert!(!Controller::retryable_connection_error(&AppError::Rejected));
}
/// 网络/网卡不可用时的重连尝试必须可回滚：保住凭据和现有会话，只推进退避。
#[tokio::test]
async fn network_failure_keeps_credential_and_backs_off() {
    let mut c = Controller {
        settings: Settings {
            credential_store: CredentialStore::System,
            reconnect_mode: ReconnectMode::NewSession,
            ..Default::default()
        },
        // 已连线状态下后台轮询才会跑；默认构造是暂停态。
        paused: false,
        ..Default::default()
    };
    c.credential = Some(Credential::new("test-user".into(), "test-password".into()));
    c.resolve_network = Arc::new(|_| Err("no interface".into()));
    c.retry_after_failure(|_| {}).await;
    assert!(c.credential.is_some(), "凭据必须保留，否则永远无法自愈");
    assert!(!c.paused, "网卡暂时消失不该像认证被拒那样停下来");
    assert_eq!(c.network_attempts, 1);
    assert!(c.last_attempt.is_some());
    // 退避窗口内不再重复尝试。
    c.retry_after_failure(|_| {}).await;
    assert_eq!(c.network_attempts, 1);
}
/// 后台地址或网卡设置变了，已建立的连接要跟着变。
#[test]
fn settings_change_invalidates_existing_binding() {
    let mut c = Controller {
        bound_network: Some(context("192.0.2.1")),
        ..Default::default()
    };
    let settings = Settings {
        interface_name: "en1".into(),
        ..Default::default()
    };
    c.apply_settings(settings);
    assert!(c.bound_network.is_none(), "换网卡后应强制重新解析并重建");
}
/// 仅内存模式只是不落盘，不是"不能重连"：开了重连就必须在进程内保留凭据。
#[tokio::test]
async fn memory_login_keeps_credential_only_when_redial_is_enabled() {
    for (mode, retained) in [
        (ReconnectMode::NewSession, true),
        (ReconnectMode::TerminateAndReconnect, true),
        (ReconnectMode::Disabled, false),
    ] {
        let mock = crate::tests::Mock::new("direct");
        let mut c = Controller {
            settings: Settings {
                server: mock.base.clone(),
                credential_store: CredentialStore::Memory,
                reconnect_mode: mode,
                ..Default::default()
            },
            ..Default::default()
        };
        c.resolve_network = Arc::new(|_| Ok(Some(context("127.0.0.1"))));
        c.connect(
            Credential::new("test-user".into(), "test-password".into()),
            "",
            false,
            |_| {},
        )
        .await
        .unwrap();
        assert_eq!(c.credential.is_some(), retained, "{mode:?}");
        assert_eq!(c.paused, mode == ReconnectMode::Disabled, "{mode:?}");
        if retained {
            assert_eq!(c.credential.as_ref().unwrap().password, "test-password");
        }
    }
}
/// 会话消失只该累计缺失次数；重连开着时 API 与凭据要留到重拨真正发生。
#[test]
fn memory_session_loss_keeps_reconnect_state_when_redial_is_enabled() {
    let mut c = Controller {
        settings: Settings {
            credential_store: CredentialStore::Memory,
            reconnect_mode: ReconnectMode::NewSession,
            ..Default::default()
        },
        api: Some(PortalClient::new("http://127.0.0.1:9/lfradius/").unwrap()),
        credential: Some(Credential::new("test-user".into(), "test-password".into())),
        selected: Some("gone".into()),
        paused: false,
        ..Default::default()
    };
    for _ in 0..3 {
        c.update_session_status();
    }
    assert_eq!(c.missing, 3);
    assert!(c.api.is_some(), "重拨还需要这个 client");
    assert!(c.credential.is_some(), "重拨还需要这份进程内凭据");
    assert_eq!(c.status, "offline");
}
/// 重连关着时这份凭据没有任何后续用途，会话消失就该立刻释放。
#[test]
fn memory_session_loss_releases_state_when_redial_is_disabled() {
    let mut c = Controller {
        settings: Settings {
            credential_store: CredentialStore::Memory,
            reconnect_mode: ReconnectMode::Disabled,
            ..Default::default()
        },
        api: Some(PortalClient::new("http://127.0.0.1:9/lfradius/").unwrap()),
        credential: Some(Credential::new("test-user".into(), "test-password".into())),
        selected: Some("gone".into()),
        ..Default::default()
    };
    c.update_session_status();
    assert!(c.api.is_none());
    assert!(c.credential.is_none());
    assert!(c.paused);
    assert_eq!(c.missing, 0);
}
/// 三次缺失检测后必须真的发起重拨，并且用的是内存里留下的凭据。
#[tokio::test]
async fn memory_redial_fires_after_three_missing_checks() {
    let mock = crate::tests::Mock::new("direct");
    let settings = Settings {
        server: mock.base.clone(),
        credential_store: CredentialStore::Memory,
        reconnect_mode: ReconnectMode::NewSession,
        ..Default::default()
    };
    let api = PortalClient::new(&settings.server).unwrap();
    api.login("test-user", "test-password").await.unwrap();
    let mut c = Controller {
        settings,
        api: Some(api),
        credential: Some(Credential::new("test-user".into(), "test-password".into())),
        selected: Some("gone".into()),
        network_state: NetworkState::Campus,
        network_observation: Some(NetworkState::Campus),
        paused: false,
        ..Default::default()
    };
    c.resolve_network = Arc::new(|_| Ok(Some(context("127.0.0.1"))));
    c.redial_tick(|_| {}).await;
    c.redial_tick(|_| {}).await;
    assert_eq!(c.missing, 2);
    assert_eq!(c.attempts, 0, "未到三次缺失不应重拨");
    assert!(c.credential.is_some());
    // 模拟三次采集跨越 12 秒：真实场景下首次缺失到现在已过门槛。
    c.missing_since = confirmed_missing_since();
    c.redial_tick(|_| {}).await;
    assert_eq!(c.attempts, 1);
    assert!(
        mock.requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| request.contains("cmcc_login_value")),
        "第三次缺失后应重新走一遍 Portal 登录"
    );
    assert!(c.credential.is_some(), "重拨后凭据仍在进程内");
    // 短时间内重复轮询会落在退避窗口里，不会追加尝试。
    c.redial_tick(|_| {}).await;
    assert_eq!(c.attempts, 1, "退避窗口内不应重复拨号");
}
/// 开关打开时，确认非校园网/未知网络禁止自动重拨；开关关闭时不受限制。
#[tokio::test]
async fn auto_redial_respects_network_environment() {
    use crate::network::campus::NetworkState;

    for state in [NetworkState::OutOfNetwork, NetworkState::Unknown] {
        let mock = crate::tests::Mock::new("direct");
        let settings = Settings {
            server: mock.base.clone(),
            credential_store: CredentialStore::Memory,
            reconnect_mode: ReconnectMode::NewSession,
            campus_network_detection: true,
            ..Default::default()
        };
        let api = PortalClient::new(&settings.server).unwrap();
        api.login("test-user", "test-password").await.unwrap();
        let mut c = Controller {
            settings,
            api: Some(api),
            credential: Some(Credential::new("test-user".into(), "test-password".into())),
            selected: Some("gone".into()),
            missing: 3,
            missing_since: confirmed_missing_since(),
            network_state: state,
            paused: false,
            bound_network: Some(context("127.0.0.1")),
            ..Default::default()
        };
        c.resolve_network = Arc::new(|_| Ok(Some(context("127.0.0.1"))));
        c.redial_tick(|_| {}).await;
        assert_eq!(c.attempts, 0, "{state:?} 不该自动重拨");
        assert!(c.credential.is_some(), "{state:?} 不该消费凭据");
    }
}

/// B1 边界：稳定 Campus 但最新观测已失效（Unknown/OutOfNetwork/未探测）时
/// 不得自动重拨——过期 Campus 不能授权重拨；恢复支持后重新允许。
#[tokio::test]
async fn stale_campus_evidence_blocks_auto_redial() {
    use crate::network::campus::NetworkState;

    // (稳定状态, 最新观测) 组合：只有「Campus + Campus」允许自动重拨。
    let cases: [(NetworkState, Option<NetworkState>); 6] = [
        (NetworkState::Campus, Some(NetworkState::Campus)),
        (NetworkState::Campus, Some(NetworkState::Unknown)),
        (NetworkState::Campus, Some(NetworkState::OutOfNetwork)),
        (NetworkState::Campus, None),
        (NetworkState::Unknown, Some(NetworkState::Campus)),
        (NetworkState::OutOfNetwork, Some(NetworkState::Campus)),
    ];
    for (state, observation) in cases.into_iter() {
        let allowed = state.allows_auto_redial() && state.supports(observation);
        let expected = state == NetworkState::Campus && observation == Some(NetworkState::Campus);
        assert_eq!(allowed, expected, "{state:?} + {observation:?}");
    }
}

/// B1 端到端：稳定 Campus、最新观测变 Unknown 后，三次缺失满 12 秒也不重拨；
/// 观测恢复 Campus 后同一条件恢复重拨。手动 connect 不受此限制（见 manual 用例）。
#[tokio::test]
async fn redial_waits_for_fresh_campus_evidence() {
    let mock = crate::tests::Mock::new("direct");
    let settings = Settings {
        server: mock.base.clone(),
        credential_store: CredentialStore::Memory,
        reconnect_mode: ReconnectMode::NewSession,
        campus_network_detection: true,
        ..Default::default()
    };
    let api = PortalClient::new(&settings.server).unwrap();
    api.login("test-user", "test-password").await.unwrap();
    let mut c = Controller {
        settings,
        api: Some(api),
        credential: Some(Credential::new("test-user".into(), "test-password".into())),
        selected: Some("gone".into()),
        missing: 3,
        missing_since: confirmed_missing_since(),
        network_state: NetworkState::Campus,
        network_observation: Some(NetworkState::Unknown),
        paused: false,
        bound_network: Some(context("127.0.0.1")),
        ..Default::default()
    };
    c.resolve_network = Arc::new(|_| Ok(Some(context("127.0.0.1"))));
    c.redial_tick(|_| {}).await;
    assert_eq!(c.attempts, 0, "最新观测失效时稳定 Campus 不得授权重拨");
    assert!(c.credential.is_some(), "不该消费凭据");

    // 观测恢复 Campus：同一条件重新允许重拨。
    c.network_observation = Some(NetworkState::Campus);
    c.redial_tick(|_| {}).await;
    assert_eq!(c.attempts, 1, "观测恢复后应重新走重拨");
}

/// 开关关闭时回退旧行为：即使最新观测失效，Campus 稳定状态照旧允许重拨。
#[tokio::test]
async fn disabled_detection_falls_back_to_legacy_redial() {
    let mock = crate::tests::Mock::new("direct");
    let settings = Settings {
        server: mock.base.clone(),
        credential_store: CredentialStore::Memory,
        reconnect_mode: ReconnectMode::NewSession,
        campus_network_detection: false,
        ..Default::default()
    };
    let api = PortalClient::new(&settings.server).unwrap();
    api.login("test-user", "test-password").await.unwrap();
    let mut c = Controller {
        settings,
        api: Some(api),
        credential: Some(Credential::new("test-user".into(), "test-password".into())),
        selected: Some("gone".into()),
        missing: 3,
        missing_since: confirmed_missing_since(),
        network_state: NetworkState::Campus,
        network_observation: Some(NetworkState::Unknown),
        paused: false,
        bound_network: Some(context("127.0.0.1")),
        ..Default::default()
    };
    c.resolve_network = Arc::new(|_| Ok(Some(context("127.0.0.1"))));
    c.redial_tick(|_| {}).await;
    assert_eq!(c.attempts, 1, "开关关闭时保持原有自动重拨行为");
}

/// B1 与掉线判定解耦：最新观测变 Unknown 不得清除或推进已有缺失证据。
#[tokio::test]
async fn observation_change_does_not_touch_missing_evidence() {
    let mock = crate::tests::Mock::new("direct");
    let settings = Settings {
        server: mock.base.clone(),
        credential_store: CredentialStore::Memory,
        reconnect_mode: ReconnectMode::NewSession,
        campus_network_detection: true,
        ..Default::default()
    };
    let api = PortalClient::new(&settings.server).unwrap();
    api.login("test-user", "test-password").await.unwrap();
    let mut c = Controller {
        settings,
        api: Some(api),
        credential: Some(Credential::new("test-user".into(), "test-password".into())),
        selected: Some("gone".into()),
        missing: 3,
        missing_since: confirmed_missing_since(),
        network_state: NetworkState::Campus,
        network_observation: Some(NetworkState::Campus),
        paused: false,
        bound_network: Some(context("127.0.0.1")),
        ..Default::default()
    };
    c.resolve_network = Arc::new(|_| Ok(Some(context("127.0.0.1"))));
    // 观测失效：missing / missing_since 必须原样保留（掉线证据是另一维度）。
    c.network_observation = Some(NetworkState::Unknown);
    assert_eq!(c.missing, 3, "观测变化不得清除缺失计数");
    assert!(c.missing_since.is_some(), "观测变化不得清除缺失时间戳");
    c.redial_tick(|_| {}).await;
    // redial_tick 先走一轮采集：成功但会话仍缺失，missing 合法推进到 4；
    // 重拨被观测失效挡住（attempts 0），missing_since 仍是首次缺失时间戳。
    assert_eq!(c.missing, 4, "采集成功但会话缺失应推进计数");
    assert_eq!(c.attempts, 0, "重拨必须被挡住");
    assert!(c.missing_since.is_some(), "缺失时间戳不得被观测变化清除");
}

/// B1 边界（daemon 侧）：网卡解析失败/无可用候选时，探测任务必须把控制器
/// 旧观测写成 Unknown + None，而不是保留过期 Campus 授权。
/// 这里直接验证 apply_network_probe 的失效语义（daemon 的失效路径调用它）。
#[tokio::test]
async fn probe_failure_clears_stale_campus_authorization() {
    let mock = crate::tests::Mock::new("direct");
    let settings = Settings {
        server: mock.base.clone(),
        credential_store: CredentialStore::Memory,
        reconnect_mode: ReconnectMode::NewSession,
        campus_network_detection: true,
        ..Default::default()
    };
    let api = PortalClient::new(&settings.server).unwrap();
    api.login("test-user", "test-password").await.unwrap();
    let mut c = Controller {
        settings,
        api: Some(api),
        credential: Some(Credential::new("test-user".into(), "test-password".into())),
        selected: Some("gone".into()),
        missing: 3,
        missing_since: confirmed_missing_since(),
        network_state: NetworkState::Campus,
        network_observation: Some(NetworkState::Campus),
        paused: false,
        bound_network: Some(context("127.0.0.1")),
        ..Default::default()
    };
    // 模拟探测任务在 resolve 失败/MAC 缺失时调用的失效路径。
    c.apply_network_probe(NetworkState::Unknown, None);
    assert_eq!(c.network_state, NetworkState::Unknown);
    assert_eq!(c.network_observation, None);
    // 失效后即使缺失证据满门槛，也不得自动重拨。
    c.redial_tick(|_| {}).await;
    assert_eq!(c.attempts, 0, "观测失效后不得自动重拨");
    assert!(c.credential.is_some(), "不得消费凭据");
}

/// P0：稳定 Campus → 网络快照变化（generation 推进）→ 新探测尚未完成时，
/// 旧 Campus 授权必须已失效，自动重拨不得发生。模拟 daemon 在世代变化时
/// 调用 apply_network_probe(Unknown, None) 的撤销路径。
#[tokio::test]
async fn generation_change_revokes_stale_campus_authorization() {
    let mock = crate::tests::Mock::new("direct");
    let settings = Settings {
        server: mock.base.clone(),
        credential_store: CredentialStore::Memory,
        reconnect_mode: ReconnectMode::NewSession,
        campus_network_detection: true,
        ..Default::default()
    };
    let api = PortalClient::new(&settings.server).unwrap();
    api.login("test-user", "test-password").await.unwrap();
    let mut c = Controller {
        settings,
        api: Some(api),
        credential: Some(Credential::new("test-user".into(), "test-password".into())),
        selected: Some("gone".into()),
        missing: 3,
        missing_since: confirmed_missing_since(),
        network_state: NetworkState::Campus,
        network_observation: Some(NetworkState::Campus),
        paused: false,
        bound_network: Some(context("127.0.0.1")),
        ..Default::default()
    };
    // 模拟 daemon 检测到 IPv4/快照变化时的撤销：旧世代授权立即失效。
    c.apply_network_probe(NetworkState::Unknown, None);
    // 新探测尚未完成，此时重拨不得发生。
    c.redial_tick(|_| {}).await;
    assert_eq!(c.attempts, 0, "世代变化后旧 Campus 授权不得重拨");
    assert!(c.credential.is_some(), "不得消费凭据");
    // 掉线证据不受影响：redial_tick 先走一轮采集（成功但会话仍缺失，missing
    // 合法推进到 4），missing_since 仍是首次缺失时间戳，未被清除。
    assert_eq!(c.missing, 4, "采集成功但会话缺失应推进计数");
    assert!(c.missing_since.is_some(), "缺失时间戳不受影响");
}

/// 三次有效缺失但时间不足 12 秒时不得重拨：防止快速采集下的过早判定。
#[tokio::test]
async fn redial_waits_for_missing_duration_threshold() {
    let mock = crate::tests::Mock::new("direct");
    let settings = Settings {
        server: mock.base.clone(),
        credential_store: CredentialStore::Memory,
        reconnect_mode: ReconnectMode::NewSession,
        ..Default::default()
    };
    let api = PortalClient::new(&settings.server).unwrap();
    api.login("test-user", "test-password").await.unwrap();
    let mut c = Controller {
        settings,
        api: Some(api),
        credential: Some(Credential::new("test-user".into(), "test-password".into())),
        selected: Some("gone".into()),
        missing: 3,
        missing_since: Some(Instant::now()),
        network_state: NetworkState::Campus,
        network_observation: Some(NetworkState::Campus),
        paused: false,
        bound_network: Some(context("127.0.0.1")),
        ..Default::default()
    };
    c.resolve_network = Arc::new(|_| Ok(Some(context("127.0.0.1"))));
    c.redial_tick(|_| {}).await;
    assert_eq!(c.attempts, 0, "缺失时间不足 12 秒不该重拨");
    assert!(c.credential.is_some(), "凭据不能被过早消费");
}

/// 认证被拒后暂停自动重拨：不再自动尝试，但凭据留着手动重试。
#[tokio::test]
async fn rejected_redial_pauses_and_keeps_credential() {
    let mock = crate::tests::Mock::new("fake");
    let settings = Settings {
        server: mock.base.clone(),
        credential_store: CredentialStore::Memory,
        reconnect_mode: ReconnectMode::NewSession,
        ..Default::default()
    };
    let api = PortalClient::new(&settings.server).unwrap();
    api.login("test-user", "test-password").await.unwrap();
    let mut c = Controller {
        settings,
        api: Some(api),
        credential: Some(Credential::new("test-user".into(), "test-password".into())),
        selected: Some("gone".into()),
        missing_since: confirmed_missing_since(),
        network_state: NetworkState::Campus,
        network_observation: Some(NetworkState::Campus),
        paused: false,
        ..Default::default()
    };
    c.resolve_network = Arc::new(|_| Ok(Some(context("127.0.0.1"))));
    for _ in 0..3 {
        c.redial_tick(|_| {}).await;
    }
    assert_eq!(c.attempts, 1);
    assert!(c.paused, "认证被拒应暂停自动重拨");
    assert!(c.message.contains("已暂停"), "{}", c.message);
    assert!(c.credential.is_some(), "暂停不等于释放，凭据留给手动重试");
    c.redial_tick(|_| {}).await;
    assert_eq!(c.attempts, 1);
}
/// 手动下线与 Forget 都是显式释放：不论凭据存在哪里都必须作废。
#[tokio::test]
async fn manual_release_paths_clear_credentials() {
    let mut c = Controller {
        settings: Settings {
            credential_store: CredentialStore::Memory,
            reconnect_mode: ReconnectMode::NewSession,
            ..Default::default()
        },
        credential: Some(Credential::new("test-user".into(), "test-password".into())),
        ..Default::default()
    };
    // 没有可用 client 时下线会失败，但手动下线本身就该释放凭据。
    assert!(c.disconnect("gone").await.is_err());
    assert!(c.credential.is_none());
    assert!(c.paused);
    c.credential = Some(Credential::new("test-user".into(), "test-password".into()));
    c.forget();
    assert!(c.credential.is_none());
    assert!(c.api.is_none());
}
/// 关掉重连后，进程内不再保留没有用途的凭据。
#[test]
fn disabling_redial_drops_retained_credential() {
    let mut c = Controller {
        settings: Settings {
            credential_store: CredentialStore::Memory,
            reconnect_mode: ReconnectMode::NewSession,
            ..Default::default()
        },
        ..Default::default()
    };
    c.credential = Some(Credential::new("test-user".into(), "test-password".into()));
    c.apply_settings(Settings {
        credential_store: CredentialStore::Memory,
        reconnect_mode: ReconnectMode::Disabled,
        ..Default::default()
    });
    assert!(c.credential.is_none());
}
/// 认证成功、恰好新增一条会话：自动绑定，并给出不带附加条件的成功提示。
#[tokio::test]
async fn portal_success_adopts_a_single_new_session() {
    let mock = crate::tests::Mock::new("direct");
    mock.script_sessions(vec![
        vec![],
        vec![crate::tests::session_json("new", "192.0.2.2")],
    ]);
    let mut c = Controller {
        settings: Settings {
            server: mock.base.clone(),
            ..Default::default()
        },
        ..Default::default()
    };
    c.resolve_network = Arc::new(|_| Ok(Some(context("127.0.0.1"))));
    let snap = c
        .connect(
            Credential::new("test-user".into(), "test-password".into()),
            "",
            false,
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!(snap.selected_id.as_deref(), Some("new"));
    assert!(snap.authenticated);
    assert_eq!(snap.message, "Portal 已确认成功");
    assert!(snap.rates.is_empty() || snap.rates.contains_key("new"));
}
/// 认证成功、但新增两条会话：认证状态保留，绝不替用户挑一条。
///
/// 挑错的代价是流量显示成别人的，更糟的是 `update_session_status` 会把
/// 别人的掉线当成自己掉线，进而触发自愈重连去动其他设备。
#[tokio::test]
async fn portal_success_with_multiple_new_sessions_asks_for_a_choice() {
    let mock = crate::tests::Mock::new("direct");
    mock.script_sessions(vec![
        vec![],
        vec![
            crate::tests::session_json("a", "192.0.2.2"),
            crate::tests::session_json("b", "192.0.2.3"),
        ],
    ]);
    let mut c = Controller {
        settings: Settings {
            server: mock.base.clone(),
            reconnect_mode: ReconnectMode::NewSession,
            ..Default::default()
        },
        ..Default::default()
    };
    c.resolve_network = Arc::new(|_| Ok(Some(context("127.0.0.1"))));
    let snap = c
        .connect(
            Credential::new("test-user".into(), "test-password".into()),
            "",
            false,
            |_| {},
        )
        .await
        .unwrap();
    assert!(snap.authenticated, "认证本身是成功的，不能被报成失败");
    assert_eq!(snap.selected_id, None, "多条新增时不得自动选第一条");
    assert!(
        snap.message.contains("尚未绑定管理会话"),
        "提示要说清没绑定：{}",
        snap.message
    );
    assert!(!snap.message.contains("失败"), "{}", snap.message);
    // 没有绑定就没有"本机会话消失"可言，缺失计数必须留在 0，
    // 否则会跨过 redial_tick 的 missing >= 3 阈值去重连。
    assert_eq!(c.missing, 0);
}
/// Portal/代拨成功但后台暂未上报会话（空列表）：统一提示等待后台同步，
/// 不提示用户去选择一条不存在的会话，也不累计缺失或触发重连。
#[tokio::test]
async fn portal_success_with_empty_backend_session_list_is_explicit() {
    let mock = crate::tests::Mock::new("dial");
    mock.script_sessions(vec![vec![], vec![]]);
    let mut c = Controller {
        settings: Settings {
            server: mock.base.clone(),
            ..Default::default()
        },
        ..Default::default()
    };
    c.resolve_network = Arc::new(|_| Ok(Some(context("127.0.0.1"))));
    let snap = c
        .connect(
            Credential::new("test-user".into(), "test-password".into()),
            "",
            false,
            |_| {},
        )
        .await
        .unwrap();
    assert!(snap.authenticated, "没有新会话不等于认证失败");
    assert_eq!(snap.status, "accepted");
    assert_eq!(snap.selected_id, None, "也不能伪造已绑定状态");
    assert_eq!(snap.message, "认证成功，正在等待后台同步");
    assert!(!snap.message.contains("选择"), "{}", snap.message);
    assert_eq!(c.missing, 0, "等待同步不算掉线");
    // 保持等待态：后续轮询一旦看到唯一新增会话就能自动绑定。
    assert!(c.awaiting_session.is_some());
    assert!(c.awaiting_session.as_ref().unwrap().is_empty());
}

/// 等待同步期间由既有会话查询恢复：后台开始上报唯一新增会话后自动绑定，
/// 全程只走 /sessions 轮询，不重新登录、不重新代拨。
#[tokio::test]
async fn waiting_state_recovers_through_session_queries_only() {
    let mock = crate::tests::Mock::new("dial");
    // 认证前基线为空、认证后仍为空；第三帧（worker 轮询）才上报新会话。
    mock.script_sessions(vec![
        vec![],
        vec![],
        vec![crate::tests::session_json("new", "192.0.2.2")],
    ]);
    let mut c = Controller {
        settings: Settings {
            server: mock.base.clone(),
            reconnect_mode: ReconnectMode::NewSession,
            ..Default::default()
        },
        ..Default::default()
    };
    c.resolve_network = Arc::new(|_| Ok(Some(context("127.0.0.1"))));
    let snap = c
        .connect(
            Credential::new("test-user".into(), "test-password".into()),
            "",
            false,
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!(snap.message, "认证成功，正在等待后台同步");

    // 模拟 5 秒 worker 的一轮采集：走同一条锁外会话查询。
    let ticket = c.begin_collect().expect("需要后台客户端");
    let result = Controller::collect(&ticket).await;
    let rows = result.rows.as_ref().expect("恢复后查询必须成功");
    assert_eq!(rows.len(), 1);
    c.finish_session_collect(ticket, result, |_| {}).await;
    assert_eq!(c.selected.as_deref(), Some("new"), "唯一新增要自动绑定");
    assert_eq!(c.status, "session_online");
    assert_eq!(c.message, "所选会话在后台在线列表中");
    assert_eq!(c.missing, 0);

    // 只允许发生一次后台登录与一次代拨：恢复期间没有重复认证。
    let requests = mock.requests.lock().unwrap();
    let logins = requests
        .iter()
        .filter(|request| request.contains("user_login"))
        .count();
    assert_eq!(logins, 1, "恢复不得重新登录后台");
    let dials = requests
        .iter()
        .filter(|request| request.contains("cmcc_login_value"))
        .count();
    assert_eq!(dials, 1, "恢复不得重新代拨");
    assert_eq!(c.attempts, 0, "不得触发自动重拨");
    assert!(c.credential.is_some(), "凭据原样保留");
}

/// 认证后的会话查询失败：同样进入等待同步（文案要能区分查询失败），
/// 并且失败只靠既有轮询重试，不升级成断线重连去重新认证。
#[tokio::test]
async fn failing_session_queries_wait_without_reconnecting() {
    let mock = crate::tests::Mock::new("dial");
    mock.fail_session_queries();
    let mut c = Controller {
        settings: Settings {
            server: mock.base.clone(),
            reconnect_mode: ReconnectMode::NewSession,
            ..Default::default()
        },
        ..Default::default()
    };
    c.resolve_network = Arc::new(|_| Ok(Some(context("127.0.0.1"))));
    let snap = c
        .connect(
            Credential::new("test-user".into(), "test-password".into()),
            "",
            false,
            |_| {},
        )
        .await
        .unwrap();
    assert!(snap.authenticated, "查询失败不等于认证失败");
    assert_eq!(snap.selected_id, None);
    assert!(
        snap.message.contains("认证成功，正在等待后台同步"),
        "{}",
        snap.message
    );
    assert!(
        snap.message.contains("会话查询失败"),
        "查询失败要与正常空数据区分：{}",
        snap.message
    );
    assert!(!snap.message.contains("选择"), "{}", snap.message);
    // 代拨成功但基线查询失败：等待基线视为空集，恢复后仍可自动绑定。
    assert!(c.awaiting_session.is_some());

    // 等待态下轮询继续失败：不推进自愈重连，凭据保留给恢复后的轮询。
    let ticket = c.begin_collect().expect("需要后台客户端");
    let result = Controller::collect(&ticket).await;
    assert!(result.rows.is_err());
    c.finish_session_collect(ticket, result, |_| {}).await;
    assert_eq!(c.network_attempts, 0, "未绑定会话时不得自愈重连");
    assert_eq!(c.attempts, 0);
    assert!(c.credential.is_some());
    assert_eq!(c.missing, 0);

    // 查询恢复（后台开始上报唯一新增会话）后走会话查询自动绑定。
    // 查询恢复但仍为空：回到统一等待文案，临时失败提示不残留。
    mock.allow_session_queries();
    mock.script_sessions(vec![vec![]]);
    let ticket = c.begin_collect().expect("需要后台客户端");
    let result = Controller::collect(&ticket).await;
    c.finish_session_collect(ticket, result, |_| {}).await;
    assert_eq!(c.status, "accepted");
    assert!(c.selected.is_none());
    assert_eq!(
        c.message, "认证成功，正在等待后台同步",
        "轮询恢复后提示要回到统一的等待文案"
    );

    mock.script_sessions(vec![vec![crate::tests::session_json("new", "192.0.2.2")]]);
    let ticket = c.begin_collect().expect("需要后台客户端");
    let result = Controller::collect(&ticket).await;
    c.finish_session_collect(ticket, result, |_| {}).await;
    assert_eq!(c.selected.as_deref(), Some("new"));
    assert_eq!(c.status, "session_online");
    let requests = mock.requests.lock().unwrap();
    let logins = requests
        .iter()
        .filter(|request| request.contains("user_login"))
        .count();
    assert_eq!(logins, 1, "全程只有连接时那一次后台登录");
}

/// 正常已绑定会话遇到可恢复轮询失败：仍按原有自愈路径重建连接。
/// 「未绑定不自愈」的门槛只针对等待后台同步，不能误伤正常连接。
#[tokio::test]
async fn bound_session_poll_failure_still_self_heals() {
    let mut c = Controller::new(Settings {
        server: "http://127.0.0.1:1/lfradius/".into(),
        reconnect_mode: ReconnectMode::NewSession,
        // 关掉探测：死端口上探测会先绕一圈公共地址，拖慢用例。
        probe_enabled: false,
        ..Default::default()
    });
    c.api = Some(PortalClient::new("http://127.0.0.1:1/lfradius/").unwrap());
    c.rows = vec![row("acct-1", 60, 0, 0)];
    c.selected = Some("acct-1".into());
    c.status = "session_online".into();
    c.paused = false;
    c.credential = Some(Credential::new("test-user".into(), "test-password".into()));
    c.resolve_network = Arc::new(|_| Ok(Some(context("127.0.0.1"))));

    let ticket = c.begin_collect().expect("需要后台客户端");
    let result = Controller::collect(&ticket).await;
    assert!(result.rows.is_err(), "端口 1 上不会有后台");
    c.finish_session_collect(ticket, result, |_| {}).await;
    assert_eq!(c.network_attempts, 1, "已绑定会话的可恢复失败仍要自愈");
    assert_eq!(c.selected.as_deref(), Some("acct-1"), "失败不能丢掉绑定");
    assert!(c.credential.is_some());
    assert!(!c.paused, "网络失败不该像认证被拒那样停下");
}

/// 仅登录后台（不认证）：沿用原有提示，要求用户自己选会话。
#[tokio::test]
async fn backend_only_login_asks_for_a_session_choice() {
    let mock = crate::tests::Mock::new("direct");
    mock.script_sessions(vec![
        vec![],
        vec![crate::tests::session_json("a", "192.0.2.2")],
    ]);
    let mut c = Controller {
        settings: Settings {
            server: mock.base.clone(),
            ..Default::default()
        },
        ..Default::default()
    };
    c.resolve_network = Arc::new(|_| Ok(Some(context("127.0.0.1"))));
    let snap = c
        .connect(
            Credential::new("test-user".into(), "test-password".into()),
            "",
            true,
            |_| {},
        )
        .await
        .unwrap();
    assert!(snap.authenticated);
    assert_eq!(snap.selected_id, None);
    assert_eq!(snap.message, "已登录用户后台；请选择要管理的会话");
}
/// 记录现有优先级：登录后台时就能按本机地址认出会话，会直接进
/// `session_online` 并返回，不进入 Portal 认证与后续绑定流程。
///
/// 因此"先按本机 IP 认领、再被新增会话覆盖"这条路径在到达 `bind_new_session`
/// 之前就短路了；这里用测试固定住这个行为，避免以后修改提示时顺手改了绑定次序。
#[tokio::test]
async fn restored_local_session_short_circuits_before_binding() {
    let mock = crate::tests::Mock::new("direct");
    mock.script_sessions(vec![vec![crate::tests::session_json("local", "127.0.0.1")]]);
    let mut c = Controller {
        settings: Settings {
            server: mock.base.clone(),
            reconnect_mode: ReconnectMode::NewSession,
            ..Default::default()
        },
        ..Default::default()
    };
    c.resolve_network = Arc::new(|_| Ok(Some(context("127.0.0.1"))));
    let snap = c
        .connect(
            Credential::new("test-user".into(), "test-password".into()),
            "",
            false,
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!(snap.selected_id.as_deref(), Some("local"));
    assert_eq!(snap.status, "session_online");
    assert_eq!(snap.message, "已恢复本机对应的在线会话");
}
/// 自动重拨（`reconnecting = true`）不会走 `clear()`；成功恢复本机会话时
/// 上一轮的丢失结论必须一起失效，不能让旧告警盖住"已恢复"。
#[tokio::test]
async fn restored_local_session_clears_the_previous_loss() {
    let mock = crate::tests::Mock::new("direct");
    mock.script_sessions(vec![vec![crate::tests::session_json("local", "127.0.0.1")]]);
    let mut c = Controller {
        settings: Settings {
            server: mock.base.clone(),
            reconnect_mode: ReconnectMode::NewSession,
            ..Default::default()
        },
        reconnecting: true,
        loss: Some(SessionLoss {
            id: "local".into(),
            kind: LossKind::Unclear,
        }),
        ..Default::default()
    };
    c.resolve_network = Arc::new(|_| Ok(Some(context("127.0.0.1"))));
    let snap = c
        .connect(
            Credential::new("test-user".into(), "test-password".into()),
            "",
            false,
            |_| {},
        )
        .await
        .unwrap();
    assert!(c.loss.is_none(), "成功恢复后旧告警不能残留");
    assert!(!c.redial_hold, "恢复连接后不应继续压着重拨");
    assert_eq!(
        snap.message, "已恢复本机对应的在线会话",
        "快照不能被上一轮的丢失文案盖住"
    );
}
/// 认证后按本机 IP 认出了会话，同时后台又多出一条别的会话：
/// 新增的不止一条，不能把"本次认证产生的会话"猜成新增的那条。
#[tokio::test]
async fn restored_local_session_survives_an_extra_new_session() {
    let mock = crate::tests::Mock::new("direct");
    mock.script_sessions(vec![
        vec![],
        vec![
            crate::tests::session_json("local", "127.0.0.1"),
            crate::tests::session_json("other", "192.0.2.9"),
        ],
    ]);
    let mut c = Controller {
        settings: Settings {
            server: mock.base.clone(),
            reconnect_mode: ReconnectMode::NewSession,
            ..Default::default()
        },
        ..Default::default()
    };
    c.resolve_network = Arc::new(|_| Ok(Some(context("127.0.0.1"))));
    let snap = c
        .connect(
            Credential::new("test-user".into(), "test-password".into()),
            "",
            false,
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!(snap.selected_id.as_deref(), Some("local"));
    assert_eq!(snap.status, "accepted");
    assert_eq!(snap.message, "Portal 已确认成功");
    assert_eq!(c.missing, 0);
}
/// 没有选中会话时，即使 `missing` 已被其他路径推高，也不能自动重拨：
/// 空值不能被解释成"任选一条会话"。
#[tokio::test]
async fn unbound_controller_never_redials() {
    let mock = crate::tests::Mock::new("direct");
    let api = PortalClient::new(&mock.base).unwrap();
    api.login("test-user", "test-password").await.unwrap();
    let mut c = Controller {
        settings: Settings {
            server: mock.base.clone(),
            reconnect_mode: ReconnectMode::NewSession,
            ..Default::default()
        },
        api: Some(api),
        credential: Some(Credential::new("test-user".into(), "test-password".into())),
        selected: None,
        missing: 3,
        missing_since: confirmed_missing_since(),
        network_state: NetworkState::Campus,
        network_observation: Some(NetworkState::Campus),
        paused: false,
        bound_network: Some(context("127.0.0.1")),
        ..Default::default()
    };
    c.resolve_network = Arc::new(|_| Ok(Some(context("127.0.0.1"))));
    c.redial_tick(|_| {}).await;
    assert_eq!(c.attempts, 0, "没有选中会话就不该发起重拨");
    assert!(c.credential.is_some(), "更不能消费凭据去重连");
    assert!(
        mock.requests
            .lock()
            .unwrap()
            .iter()
            .all(|request| !request.contains("cmcc_login_value")),
        "未绑定会话时不得走 Portal 认证"
    );
}
/// 没有绑定会话时，后台列表怎么变都不算"本机会话掉线"。
#[test]
fn unbound_controller_never_reports_a_drop() {
    let mut c = Controller {
        api: Some(PortalClient::new("http://127.0.0.1:9/lfradius/").unwrap()),
        rows: vec![row("a", 1, 0, 0), row("b", 1, 0, 0)],
        selected: None,
        status: "accepted".into(),
        ..Default::default()
    };
    for _ in 0..5 {
        c.update_session_status();
    }
    assert_eq!(c.missing, 0, "没有选中会话就不该累计缺失次数");
    assert_eq!(c.status, "accepted", "状态不能被改写成 offline");
    assert!(c.selected.is_none(), "更不能顺手绑定其中一条");
}
fn session(id: &str, ip: &str) -> OnlineSession {
    OnlineSession {
        radacctid: id.into(),
        username: "test-user".into(),
        acctstarttime: String::new(),
        acctsessiontime: 60,
        framedipaddress: Some(ip.parse().unwrap()),
        acctinputoctets: 0,
        acctoutputoctets: 0,
    }
}
/// 本机地址固定为 192.0.2.1，后台会话用别的地址，模拟"本机 IP 不在列表"。
fn observing(rows: Vec<OnlineSession>, selected: &str) -> Controller {
    Controller {
        rows,
        selected: Some(selected.into()),
        current_network: Some(context("192.0.2.1")),
        ..Default::default()
    }
}
fn crowded_elsewhere() -> Vec<OnlineSession> {
    vec![
        session("other-1", "203.0.113.11"),
        session("other-2", "203.0.113.12"),
        session("other-3", "203.0.113.13"),
    ]
}
/// 原会话还在，只是本机换了地址：不是丢失，绝不能提示被挤下线。
#[test]
fn changed_local_ip_with_session_present_is_not_a_loss() {
    let mut c = observing(vec![session("mine", "203.0.113.11")], "mine");
    c.update_session_status();
    assert_eq!(c.missing, 0);
    assert_eq!(c.status, "session_online");
    assert!(c.loss.is_none());
    assert!(!c.redial_hold);
}
/// 会话消失 + 本机 IP 不在列表 + 在线会话超过 2 条 + 连接异常 → 高疑似。
#[test]
fn suspected_eviction_needs_crowding_and_a_connection_fault() {
    let mut c = observing(crowded_elsewhere(), "mine");
    c.settings.reconnect_mode = ReconnectMode::NewSession;
    c.last_poll_failure = Some(Instant::now());
    c.update_session_status();
    assert_eq!(
        c.loss.as_ref().map(|loss| loss.kind),
        Some(LossKind::SuspectedEviction)
    );
    assert_eq!(c.loss.as_ref().unwrap().id, "mine");
    assert!(c.redial_hold, "高疑似时必须暂停自动抢线");
    assert!(
        c.loss_message(c.loss.as_ref().unwrap())
            .contains("疑似已被其他设备挤下线"),
        "{}",
        c.message
    );
    assert!(c.message.contains("自动重拨已暂停"), "{}", c.message);
}
/// 「连接异常」的证据只有两分钟时效：更早的失败不能再当作抢线依据。
///
/// 这一项用 `Instant` 而非墙上时钟，所以窗口判断不会被系统时间调整影响。
#[test]
fn poll_failure_evidence_expires_after_two_minutes() {
    let mut stale = observing(crowded_elsewhere(), "mine");
    stale.settings.reconnect_mode = ReconnectMode::NewSession;
    stale.last_poll_failure = Some(Instant::now() - Duration::from_secs(121));
    stale.update_session_status();
    assert_eq!(
        stale.loss.as_ref().map(|loss| loss.kind),
        Some(LossKind::Unclear),
        "超过两分钟的历史失败不能升级成疑似被挤下线"
    );
    assert!(!stale.redial_hold, "证据过期就不该停掉重拨");

    let mut fresh = observing(crowded_elsewhere(), "mine");
    fresh.settings.reconnect_mode = ReconnectMode::NewSession;
    fresh.last_poll_failure = Some(Instant::now() - Duration::from_secs(119));
    fresh.update_session_status();
    assert_eq!(
        fresh.loss.as_ref().map(|loss| loss.kind),
        Some(LossKind::SuspectedEviction),
        "窗口内的失败仍算证据"
    );
    assert!(fresh.redial_hold);
}
/// 后台一条会话都没上报地址时，不能断言"本机 IP 不在列表里"。
///
/// 那只是数据不全（`framedipaddress` 可以缺失），不是被挤下线的证据；
/// 把它当成 `Some(false)` 会让「地址缺失 + 后台抖动」这种无关组合误报抢占。
#[test]
fn sessions_without_reported_addresses_are_not_eviction_evidence() {
    let rows: Vec<OnlineSession> = ["other-1", "other-2", "other-3"]
        .iter()
        .map(|id| OnlineSession {
            radacctid: (*id).into(),
            username: "test-user".into(),
            acctstarttime: String::new(),
            acctsessiontime: 60,
            framedipaddress: None,
            acctinputoctets: 0,
            acctoutputoctets: 0,
        })
        .collect();
    let mut c = observing(rows, "mine");
    c.settings.reconnect_mode = ReconnectMode::NewSession;
    c.last_poll_failure = Some(Instant::now());
    c.update_session_status();
    assert_eq!(
        c.loss.as_ref().map(|loss| loss.kind),
        Some(LossKind::Unclear),
        "地址缺失只能算证据不足，不能升级成疑似被挤下线"
    );
    assert!(!c.redial_hold, "证据不足时不该停掉自动重拨");
}
/// 同样的丢失，但只剩两条会话：不能升级成多设备抢占。
#[test]
fn session_loss_with_two_sessions_stays_unclear() {
    let mut c = observing(
        vec![
            session("other-1", "203.0.113.11"),
            session("other-2", "203.0.113.12"),
        ],
        "mine",
    );
    c.last_poll_failure = Some(Instant::now());
    c.update_session_status();
    assert_eq!(
        c.loss.as_ref().map(|loss| loss.kind),
        Some(LossKind::Unclear)
    );
    assert!(!c.redial_hold, "证据不足时不应停掉重拨");
    assert!(c.message.contains("无法确认"), "{}", c.message);
    assert!(!c.message.contains("挤下线。"), "{}", c.message);
}
/// 只剩一条别人的会话，同样只是"原因不明"。
#[test]
fn session_loss_with_one_session_stays_unclear() {
    let mut c = observing(vec![session("other-1", "203.0.113.11")], "mine");
    c.last_poll_failure = Some(Instant::now());
    c.update_session_status();
    assert_eq!(
        c.loss.as_ref().map(|loss| loss.kind),
        Some(LossKind::Unclear)
    );
    assert!(!c.redial_hold);
}
/// 三条会话里包含本机 IP：抢占证据不成立，哪怕列表很热闹。
#[test]
fn crowded_list_with_matching_ip_is_not_eviction() {
    let mut c = observing(
        vec![
            session("other-1", "203.0.113.11"),
            session("other-2", "203.0.113.12"),
            session("same-ip-other-id", "192.0.2.1"),
        ],
        "mine",
    );
    c.last_poll_failure = Some(Instant::now());
    c.update_session_status();
    assert_eq!(
        c.loss.as_ref().map(|loss| loss.kind),
        Some(LossKind::Unclear)
    );
    assert!(!c.redial_hold);
}
/// 原会话还在、列表又超过 2 条：只是"设备多"，不是被挤。
#[test]
fn crowded_list_with_selected_session_present_never_alerts() {
    let mut rows = crowded_elsewhere();
    rows.push(session("mine", "192.0.2.1"));
    let mut c = observing(rows, "mine");
    c.last_poll_failure = Some(Instant::now());
    c.update_session_status();
    assert!(c.loss.is_none());
    assert_eq!(c.status, "session_online");
}
/// 解析不到本机 IP 时证据不足：只能给"原因不明"。
#[test]
fn unknown_local_ip_never_counts_as_eviction() {
    let mut c = observing(crowded_elsewhere(), "mine");
    c.current_network = None;
    c.last_poll_failure = Some(Instant::now());
    c.update_session_status();
    assert_eq!(
        c.loss.as_ref().map(|loss| loss.kind),
        Some(LossKind::Unclear)
    );
    assert!(!c.redial_hold);
}
/// 查询失败不能被当成"所有会话都消失了"。
#[tokio::test]
async fn failed_poll_does_not_claim_a_loss() {
    let mut c = Controller {
        settings: Settings {
            server: "http://127.0.0.1:9/lfradius/".into(),
            ..Default::default()
        },
        api: Some(PortalClient::new("http://127.0.0.1:9/lfradius/").unwrap()),
        selected: Some("mine".into()),
        bound_network: Some(context("192.0.2.1")),
        current_network: Some(context("192.0.2.1")),
        ..Default::default()
    };
    c.resolve_network = Arc::new(|_| Ok(Some(context("192.0.2.1"))));
    c.redial_tick(|_| {}).await;
    assert!(c.loss.is_none(), "请求失败时没有任何会话消失的证据");
    assert_eq!(c.missing, 0, "缺失计数只在成功列表上推进");
    assert!(c.last_poll_failure.is_some(), "失败要留作后续连接异常证据");
    assert!(!c.message.contains("消失"), "{}", c.message);
}
/// backend-only 登录会置 `paused = true`；监测不能再被它挡住。
#[tokio::test]
async fn paused_backend_only_session_still_monitors() {
    let mock = crate::tests::Mock::new("direct");
    let api = PortalClient::new(&mock.base).unwrap();
    api.login("test-user", "test-password").await.unwrap();
    let mut c = Controller {
        settings: Settings {
            server: mock.base.clone(),
            reconnect_mode: ReconnectMode::NewSession,
            ..Default::default()
        },
        api: Some(api),
        selected: Some("mine".into()),
        paused: true,
        bound_network: Some(context("192.0.2.1")),
        current_network: Some(context("192.0.2.1")),
        ..Default::default()
    };
    c.resolve_network = Arc::new(|_| Ok(Some(context("192.0.2.1"))));
    c.redial_tick(|_| {}).await;
    assert_eq!(c.missing, 1, "暂停重拨不等于停止监测");
    assert!(c.loss.is_some(), "会话消失必须被发现");
    assert_eq!(c.attempts, 0, "暂停状态下不能自动重拨");
}
/// 重连关闭时仍要监测；否则用户看不到会话已经掉了。
#[tokio::test]
async fn reconnect_disabled_still_monitors() {
    let mock = crate::tests::Mock::new("direct");
    let api = PortalClient::new(&mock.base).unwrap();
    api.login("test-user", "test-password").await.unwrap();
    let mut c = Controller {
        settings: Settings {
            server: mock.base.clone(),
            ..Default::default()
        },
        api: Some(api),
        selected: Some("mine".into()),
        paused: true,
        bound_network: Some(context("192.0.2.1")),
        current_network: Some(context("192.0.2.1")),
        ..Default::default()
    };
    c.resolve_network = Arc::new(|_| Ok(Some(context("192.0.2.1"))));
    c.redial_tick(|_| {}).await;
    assert_eq!(c.missing, 1);
    assert!(c.loss.is_some());
    assert_eq!(c.attempts, 0);
}
/// 疑似被挤后即使连续缺失三次，也不能自动重拨去抢别人的线。
#[tokio::test]
async fn eviction_hold_blocks_repeated_redial() {
    let mock = crate::tests::Mock::new("direct");
    mock.script_sessions(vec![
        crowded_elsewhere()
            .iter()
            .map(|row| crate::tests::session_json(&row.radacctid, "203.0.113.11"))
            .collect(),
    ]);
    let api = PortalClient::new(&mock.base).unwrap();
    api.login("test-user", "test-password").await.unwrap();
    let mut c = Controller {
        settings: Settings {
            reconnect_mode: ReconnectMode::NewSession,
            ..Default::default()
        },
        api: Some(api),
        credential: Some(Credential::new("test-user".into(), "test-password".into())),
        selected: Some("mine".into()),
        paused: false,
        bound_network: Some(context("192.0.2.1")),
        current_network: Some(context("192.0.2.1")),
        last_poll_failure: Some(Instant::now()),
        ..Default::default()
    };
    c.resolve_network = Arc::new(|_| Ok(Some(context("192.0.2.1"))));
    for _ in 0..5 {
        c.redial_tick(|_| {}).await;
    }
    assert!(c.redial_hold);
    assert_eq!(c.attempts, 0, "疑似被挤下线后不得自动抢线");
    assert!(
        !mock
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| request.contains("cmcc_login_value")),
        "不应重新走 Portal 认证"
    );
}
/// 同一告警只在状态变化时写一次日志，不随每轮轮询刷屏。
#[test]
fn suspected_eviction_is_logged_once() {
    let logs = crate::logging::LogBuffer::default();
    logs.set_enabled(true);
    let mut c = Controller {
        settings: Settings {
            log_enabled: true,
            ..Default::default()
        },
        logs: logs.clone(),
        rows: crowded_elsewhere(),
        selected: Some("mine".into()),
        current_network: Some(context("192.0.2.1")),
        last_poll_failure: Some(Instant::now()),
        ..Default::default()
    };
    for _ in 0..5 {
        c.update_session_status();
    }
    let hits = logs
        .entries()
        .iter()
        .filter(|entry| entry.code == "session.evicted_suspected")
        .count();
    assert_eq!(hits, 1, "同一目标丢失只该留下一条告警");
    assert!(
        logs.entries()
            .iter()
            .all(|entry| !entry.message.contains("已经确认")),
        "日志不能把推测写成事实"
    );
}
/// Memory + 未开重拨会立刻释放本地态，但告警文案与目标 ID 必须留下。
#[test]
fn memory_release_keeps_the_loss_notice() {
    let mut c = Controller {
        settings: Settings {
            credential_store: CredentialStore::Memory,
            reconnect_mode: ReconnectMode::Disabled,
            ..Default::default()
        },
        api: Some(PortalClient::new("http://127.0.0.1:9/lfradius/").unwrap()),
        credential: Some(Credential::new("test-user".into(), "test-password".into())),
        rows: crowded_elsewhere(),
        selected: Some("mine".into()),
        current_network: Some(context("192.0.2.1")),
        last_poll_failure: Some(Instant::now()),
        ..Default::default()
    };
    c.update_session_status();
    assert!(c.api.is_none() && c.selected.is_none(), "本地态应被释放");
    let snap = c.snapshot();
    assert!(
        snap.message.contains("疑似已被其他设备挤下线"),
        "{}",
        snap.message
    );
    assert_eq!(c.loss.as_ref().unwrap().id, "mine", "判断依据不能被清理掉");
}
/// 丢失后后台又冒出一条新会话：不能自动认领，它更可能是挤掉本机的设备。
#[test]
fn new_session_after_loss_is_not_auto_bound() {
    let mut c = Controller {
        rows: vec![session("someone-else", "203.0.113.11")],
        selected: None,
        awaiting_session: Some(HashSet::new()),
        loss: Some(SessionLoss {
            id: "mine".into(),
            kind: LossKind::Unclear,
        }),
        current_network: Some(context("192.0.2.1")),
        ..Default::default()
    };
    c.bind_new_session();
    assert!(c.selected.is_none(), "不能把别人的会话当成本机");
    assert!(c.awaiting_session.is_some(), "等待态交给用户显式处理");
}
/// 手动重新连接是唯一的恢复入口：旧告警与抢占暂停都要失效。
#[tokio::test]
async fn manual_reconnect_clears_the_eviction_hold() {
    let mock = crate::tests::Mock::new("direct");
    let mut c = Controller {
        settings: Settings {
            server: mock.base.clone(),
            reconnect_mode: ReconnectMode::NewSession,
            ..Default::default()
        },
        loss: Some(SessionLoss {
            id: "mine".into(),
            kind: LossKind::SuspectedEviction,
        }),
        redial_hold: true,
        ..Default::default()
    };
    c.resolve_network = Arc::new(|_| Ok(Some(context("127.0.0.1"))));
    c.connect(
        Credential::new("test-user".into(), "test-password".into()),
        "",
        false,
        |_| {},
    )
    .await
    .unwrap();
    assert!(c.loss.is_none(), "旧结论不能残留到新连接");
    assert!(!c.redial_hold, "手动重连后应恢复正常的重拨逻辑");
}
/// 选择会话只是换了管理目标，不等于本机已经安全上线。
///
/// 「疑似被挤下线」期间的自动重拨保护不能被一次普通 UI 选择解除：用户
/// 随手点中的那条很可能是挤掉本机的设备，恢复重拨会用本机账号再认证一次，
/// 反而可能把对方挤下去。要恢复只能显式重新连接。
#[test]
fn selecting_a_session_does_not_lift_the_eviction_hold() {
    let mut c = Controller {
        settings: Settings {
            reconnect_mode: ReconnectMode::NewSession,
            ..Default::default()
        },
        rows: crowded_elsewhere(),
        selected: Some("mine".into()),
        current_network: Some(context("192.0.2.1")),
        last_poll_failure: Some(Instant::now()),
        ..Default::default()
    };
    c.update_session_status();
    assert_eq!(
        c.loss.as_ref().map(|loss| loss.kind),
        Some(LossKind::SuspectedEviction),
        "前置条件：应当已判定为疑似被挤下线"
    );
    assert!(c.redial_hold);
    c.select("other-1").unwrap();
    assert!(c.loss.is_none(), "换目标后旧目标的告警应当消失");
    assert!(c.redial_hold, "选择会话不得解除疑似被挤下线期间的重拨保护");
}
/// 低频刷新也要判定，但不能替代 5 秒 worker 的缺失计数。
#[tokio::test]
async fn refresh_observes_without_advancing_missing() {
    let mock = crate::tests::Mock::new("direct");
    mock.script_sessions(vec![vec![
        crate::tests::session_json("other-1", "203.0.113.11"),
        crate::tests::session_json("other-2", "203.0.113.12"),
        crate::tests::session_json("other-3", "203.0.113.13"),
    ]]);
    let api = PortalClient::new(&mock.base).unwrap();
    api.login("test-user", "test-password").await.unwrap();
    let mut c = Controller {
        settings: Settings {
            server: mock.base.clone(),
            reconnect_mode: ReconnectMode::NewSession,
            ..Default::default()
        },
        api: Some(api),
        selected: Some("mine".into()),
        bound_network: Some(context("192.0.2.1")),
        current_network: Some(context("192.0.2.1")),
        ..Default::default()
    };
    c.resolve_network = Arc::new(|_| Ok(Some(context("192.0.2.1"))));
    c.refresh().await.unwrap();
    assert_eq!(c.missing, 0, "计数只由 5 秒 worker 推进");
    assert!(c.loss.is_some(), "刷新仍要更新丢失状态");
    assert_eq!(c.status, "offline");
}
/// 三次以上监测都不应把多条会话按顺序绑定给本机。
#[test]
fn multiple_new_sessions_are_never_bound_in_list_order() {
    let mut c = Controller {
        rows: vec![
            session("first", "203.0.113.11"),
            session("second", "203.0.113.12"),
            session("third", "203.0.113.13"),
        ],
        awaiting_session: Some(HashSet::new()),
        current_network: Some(context("203.0.113.11")),
        ..Default::default()
    };
    c.bind_new_session();
    assert!(c.selected.is_none(), "多条新增时必须让用户自己选");
}
fn portal_auth_requests(mock: &crate::tests::Mock) -> usize {
    mock.requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.contains("user_login") || request.contains("cmcc_login_value"))
        .count()
}
/// 保护不是"这一轮列表里还有选中会话"就能解除的。
///
/// 从原会话丢失 → 改选另一条在线会话 → 成功轮询若干次 → 新目标也消失，
/// 全程都不允许自动重拨，也不允许出现一次 Portal 认证请求。
#[tokio::test]
async fn eviction_hold_survives_polls_and_a_second_loss() {
    let mock = crate::tests::Mock::new("direct");
    let crowded = vec![
        crate::tests::session_json("other-1", "203.0.113.11"),
        crate::tests::session_json("other-2", "203.0.113.12"),
    ];
    mock.script_sessions(vec![
        crowded.clone(),
        crowded,
        vec![crate::tests::session_json("other-2", "203.0.113.12")],
    ]);
    let api = PortalClient::new(&mock.base).unwrap();
    api.login("test-user", "test-password").await.unwrap();
    let auth_before = portal_auth_requests(&mock);
    let mut c = Controller {
        settings: Settings {
            server: mock.base.clone(),
            reconnect_mode: ReconnectMode::NewSession,
            ..Default::default()
        },
        api: Some(api),
        credential: Some(Credential::new("test-user".into(), "test-password".into())),
        selected: Some("mine".into()),
        loss: Some(SessionLoss {
            id: "mine".into(),
            kind: LossKind::SuspectedEviction,
        }),
        redial_hold: true,
        paused: false,
        bound_network: Some(context("192.0.2.1")),
        current_network: Some(context("192.0.2.1")),
        ..Default::default()
    };
    c.resolve_network = Arc::new(|_| Ok(Some(context("192.0.2.1"))));
    c.redial_tick(|_| {}).await;
    assert!(c.redial_hold, "原会话仍缺失时保护不能被轮询清掉");
    c.select("other-1").unwrap();
    assert!(c.redial_hold, "切换会话不能解除保护");
    c.redial_tick(|_| {}).await;
    assert_eq!(c.status, "session_online");
    assert!(c.redial_hold, "成功轮询看到选中会话在线也不能解除保护");
    let snap = c.snapshot();
    assert!(snap.background_paused, "保护生效时后台必须保持暂停");
    assert!(
        snap.message.contains("自动重拨仍未恢复"),
        "提示必须说明保护仍在：{}",
        snap.message
    );
    for _ in 0..4 {
        c.redial_tick(|_| {}).await;
    }
    assert!(c.missing >= 3, "前置条件：新目标也应累计到重拨阈值");
    assert!(c.redial_hold);
    assert_eq!(c.attempts, 0, "保护期间不得自动重拨");
    assert!(c.credential.is_some(), "凭据不能被消费");
    assert!(c.api.is_some(), "监测不能停");
    assert_eq!(
        portal_auth_requests(&mock),
        auth_before,
        "保护期间不得发起任何 Portal 认证"
    );
}
/// 保护期间遇到真实传输层失败：监测继续，失败自愈不得重新认证。
#[tokio::test]
async fn eviction_hold_blocks_recovery_after_network_poll_failure() {
    let mock = crate::tests::Mock::new("direct");
    let mut c = Controller {
        settings: Settings {
            server: mock.base.clone(),
            reconnect_mode: ReconnectMode::NewSession,
            ..Default::default()
        },
        // 打不通的本地端口：模拟传输层失败，不依赖外部 Portal。
        api: Some(PortalClient::new("http://127.0.0.1:9/lfradius/").unwrap()),
        credential: Some(Credential::new("test-user".into(), "test-password".into())),
        selected: Some("mine".into()),
        loss: Some(SessionLoss {
            id: "mine".into(),
            kind: LossKind::SuspectedEviction,
        }),
        redial_hold: true,
        paused: false,
        bound_network: Some(context("192.0.2.1")),
        current_network: Some(context("192.0.2.1")),
        ..Default::default()
    };
    c.resolve_network = Arc::new(|_| Ok(Some(context("192.0.2.1"))));
    c.redial_tick(|_| {}).await;
    assert!(c.api.is_some(), "保护期间监测不能停");
    assert!(!c.paused, "保护期间不能把后台监测关掉");
    assert_eq!(c.attempts, 0, "失败自愈不得发起重拨");
    assert_eq!(c.network_attempts, 0, "失败自愈根本不应启动");
    assert!(c.credential.is_some(), "凭据不能被消费");
    assert!(c.redial_hold, "错误不应解除保护");
    assert!(
        c.last_poll_failure.is_some(),
        "传输层失败仍应作为本机连接异常的证据"
    );
    assert_eq!(portal_auth_requests(&mock), 0, "不得发起 Portal 认证");
    assert!(
        mock.requests.lock().unwrap().is_empty(),
        "保护期间不应向后台发送任何请求"
    );
}
/// 保护期间遇到后台拒绝（Cookie 失效）同样不能借自愈重新认证；
/// 这类错误也不能记成本机连接异常。
#[tokio::test]
async fn eviction_hold_blocks_recovery_after_rejected_poll() {
    let mock = crate::tests::Mock::new("direct");
    // 不登录：onlinelog 返回 success:0，客户端映射为 Rejected。
    let api = PortalClient::new(&mock.base).unwrap();
    let mut c = Controller {
        settings: Settings {
            server: mock.base.clone(),
            reconnect_mode: ReconnectMode::NewSession,
            ..Default::default()
        },
        api: Some(api),
        credential: Some(Credential::new("test-user".into(), "test-password".into())),
        selected: Some("mine".into()),
        loss: None,
        redial_hold: true,
        paused: false,
        bound_network: Some(context("192.0.2.1")),
        current_network: Some(context("192.0.2.1")),
        ..Default::default()
    };
    c.resolve_network = Arc::new(|_| Ok(Some(context("192.0.2.1"))));
    c.redial_tick(|_| {}).await;
    assert!(c.api.is_some(), "保护期间监测不能停");
    assert!(!c.paused, "保护期间不能把后台监测关掉");
    assert_eq!(c.attempts, 0);
    assert!(c.credential.is_some(), "凭据不能被消费");
    assert!(c.redial_hold);
    assert!(
        c.last_poll_failure.is_none(),
        "业务拒绝不能当成本机网络异常的证据"
    );
    assert_eq!(portal_auth_requests(&mock), 0, "不得发起 Portal 认证");
    assert!(
        mock.requests
            .lock()
            .unwrap()
            .iter()
            .all(|request| request.contains("onlinelog")),
        "只允许继续查询会话"
    );
}
/// 本机地址判定必须是保守三态：未知不等于不匹配。
#[test]
fn local_ip_lookup_is_tri_state() {
    let c = Controller {
        current_network: Some(context("192.0.2.1")),
        ..Default::default()
    };
    let unknown = |id: &str| {
        let mut row = session(id, "203.0.113.99");
        row.framedipaddress = None;
        row
    };
    assert_eq!(c.local_ip_in(&[session("a", "192.0.2.1")]), Some(true));
    assert_eq!(c.local_ip_in(&crowded_elsewhere()), Some(false));
    assert_eq!(c.local_ip_in(&[unknown("a"), unknown("b")]), None);
    assert_eq!(
        c.local_ip_in(&[session("a", "203.0.113.11"), unknown("b")]),
        None,
        "存在未知地址时不能断言本机不在列表"
    );
    assert_eq!(
        c.local_ip_in(&[unknown("a"), session("b", "192.0.2.1")]),
        Some(true),
        "命中优先于未知"
    );
    assert_eq!(c.local_ip_in(&[]), Some(false), "空列表没有任何未知项");
}
/// 部分会话缺地址时，「本机 IP 不在列表」不成立，只能降级成原因不明。
#[test]
fn partial_unknown_addresses_downgrade_eviction_to_unclear() {
    let mut c = observing(
        vec![
            session("other-1", "203.0.113.11"),
            session("other-2", "203.0.113.12"),
            {
                let mut row = session("other-3", "203.0.113.13");
                row.framedipaddress = None;
                row
            },
        ],
        "mine",
    );
    c.settings.reconnect_mode = ReconnectMode::NewSession;
    c.last_poll_failure = Some(Instant::now());
    c.update_session_status();
    assert_eq!(
        c.loss.as_ref().map(|loss| loss.kind),
        Some(LossKind::Unclear),
        "证据不完整时不能判成疑似被挤下线"
    );
    assert!(!c.redial_hold, "原因不明时不应停掉自动重拨");
}
/// 只有传输层失败/超时能当作本机连接异常；后台、登录态、解析错误都不算。
#[test]
fn only_transport_failures_are_connection_evidence() {
    assert!(Controller::poll_failure_is_network(&AppError::Network(
        crate::NetworkFault::Connect
    )));
    assert!(Controller::poll_failure_is_network(&AppError::Network(
        crate::NetworkFault::Timeout
    )));
    assert!(Controller::poll_failure_is_network(&AppError::Timeout(
        "下线确认"
    )));
    for error in [
        AppError::Http(500),
        AppError::Http(503),
        AppError::Rejected,
        AppError::InvalidResponse("后台会话列表缺少字段"),
        AppError::Redirect,
    ] {
        assert!(
            !Controller::poll_failure_is_network(&error),
            "{error:?} 不能当作本机连接异常"
        );
    }
}
/// 成功轮询后，之前的失败证据要清掉，不能继续留着升级下一次判定。
#[tokio::test]
async fn successful_poll_clears_the_failure_evidence() {
    let mock = crate::tests::Mock::new("direct");
    mock.script_sessions(vec![vec![crate::tests::session_json("mine", "192.0.2.1")]]);
    let api = PortalClient::new(&mock.base).unwrap();
    api.login("test-user", "test-password").await.unwrap();
    let mut c = Controller {
        settings: Settings {
            server: mock.base.clone(),
            reconnect_mode: ReconnectMode::NewSession,
            ..Default::default()
        },
        api: Some(api),
        selected: Some("mine".into()),
        last_poll_failure: Some(Instant::now()),
        paused: false,
        bound_network: Some(context("192.0.2.1")),
        current_network: Some(context("192.0.2.1")),
        ..Default::default()
    };
    c.resolve_network = Arc::new(|_| Ok(Some(context("192.0.2.1"))));
    c.redial_tick(|_| {}).await;
    assert!(c.last_poll_failure.is_none(), "成功轮询后旧证据必须失效");
    assert_eq!(c.missing, 0);
    assert_eq!(c.status, "session_online");
}
fn account(plan: &str) -> AccountInfo {
    AccountInfo {
        plan: plan.into(),
        bandwidth: None,
        expires_on: None,
        unpurchased: false,
    }
}
/// 快照只回滚“连接相关”的状态；失败证据、重试计数、凭据与 `reconnecting`
/// 必须保持调用方在 `connect()` 返回后写入的新值。
#[test]
fn reconnect_checkpoint_restores_connection_state_and_keeps_new_evidence() {
    let mut c = Controller {
        api: Some(PortalClient::new("http://127.0.0.1:9/lfradius/").unwrap()),
        credential: Some(Credential::new("old-user".into(), "old-pass".into())),
        account: Some(account("旧套餐")),
        rows: vec![row("mine", 60, 1, 2)],
        selected: Some("mine".into()),
        awaiting_session: Some(["mine".to_owned()].into_iter().collect()),
        latest_rates: HashMap::from([(
            "mine".to_owned(),
            Rate {
                upload_bps: Some(1.0),
                download_bps: Some(2.0),
                sample_seconds: Some(5),
            },
        )]),
        paused: false,
        status: "session_online".into(),
        message: "旧提示".into(),
        missing: 2,
        loss: Some(SessionLoss {
            id: "mine".into(),
            kind: LossKind::Unclear,
        }),
        redial_hold: true,
        bound_network: Some(context("192.0.2.1")),
        current_network: Some(context("192.0.2.1")),
        last_poll_failure: Some(Instant::now()),
        attempts: 2,
        network_attempts: 3,
        ..Default::default()
    };
    let checkpoint = ReconnectCheckpoint::capture(&c);
    let evidence = Instant::now();
    c.api = None;
    c.account = Some(account("被丢弃的新套餐"));
    c.rows.clear();
    c.selected = Some("other".into());
    c.awaiting_session = None;
    c.latest_rates.clear();
    c.paused = true;
    c.status = "error".into();
    c.message = "新提示".into();
    c.missing = 9;
    c.loss = None;
    c.redial_hold = false;
    c.bound_network = Some(context("192.0.2.9"));
    // 以下属于“失败后必须保留的新证据/新决策”，快照不应覆盖。
    c.current_network = Some(context("192.0.2.9"));
    c.last_poll_failure = Some(evidence);
    c.attempts = 0;
    c.network_attempts = 4;
    c.credential = None;
    c.reconnecting = true;
    checkpoint.restore(&mut c);
    assert!(c.api.is_some(), "旧 client 必须退回");
    assert_eq!(c.account.as_ref().map(|a| a.plan.as_str()), Some("旧套餐"));
    assert_eq!(c.rows.len(), 1);
    assert_eq!(c.selected.as_deref(), Some("mine"));
    assert!(c.awaiting_session.is_some());
    assert_eq!(c.latest_rates.len(), 1);
    assert!(!c.paused);
    assert_eq!(c.status, "session_online");
    assert_eq!(c.message, "旧提示");
    assert_eq!(c.missing, 2);
    assert!(c.loss.is_some());
    assert!(c.redial_hold, "全量回滚不能顺手解除保护");
    assert_eq!(
        c.bound_network.as_ref().map(|n| n.ipv4.as_str()),
        Some("192.0.2.1")
    );
    // 失败证据与调度字段保持“新值”。
    assert_eq!(
        c.current_network.as_ref().map(|n| n.ipv4.as_str()),
        Some("192.0.2.9"),
        "新解析到的网卡地址不能回滚"
    );
    assert_eq!(c.last_poll_failure, Some(evidence));
    assert_eq!(c.attempts, 0);
    assert_eq!(c.network_attempts, 4);
    assert!(c.credential.is_none());
    assert!(c.reconnecting);
}
/// 认证被拒后的部分回滚：旧连接相关字段退回，`paused`/`status`/`message`
/// 与新的 `loss` 结论保留，不能被旧快照盖掉。
#[test]
fn reconnect_checkpoint_connection_restore_keeps_the_rejected_decision() {
    let mut c = Controller {
        api: Some(PortalClient::new("http://127.0.0.1:9/lfradius/").unwrap()),
        account: Some(account("旧套餐")),
        rows: vec![row("mine", 60, 0, 0)],
        selected: Some("mine".into()),
        bound_network: Some(context("192.0.2.1")),
        loss: Some(SessionLoss {
            id: "mine".into(),
            kind: LossKind::SuspectedEviction,
        }),
        ..Default::default()
    };
    let checkpoint = ReconnectCheckpoint::capture(&c);
    c.api = None;
    c.account = None;
    c.rows.clear();
    c.selected = Some("other".into());
    c.bound_network = Some(context("192.0.2.9"));
    c.status = "error".into();
    c.message = "认证被拒".into();
    c.paused = true;
    c.loss = None;
    checkpoint.restore_connection(&mut c);
    assert!(c.api.is_some(), "新连接已被丢弃，旧 client 必须退回");
    assert_eq!(c.account.as_ref().map(|a| a.plan.as_str()), Some("旧套餐"));
    assert_eq!(c.selected.as_deref(), Some("mine"));
    assert_eq!(
        c.bound_network.as_ref().map(|n| n.ipv4.as_str()),
        Some("192.0.2.1"),
        "绑定地址不能指向被丢弃的新连接"
    );
    assert_eq!(c.status, "error");
    assert_eq!(c.message, "认证被拒");
    assert!(c.paused);
    assert!(c.loss.is_none(), "新的失败结论不能被旧快照恢复");
}
/// 保护期间根本不会拍快照（准入在 `capture` 之前）；即便拍到 `true`，
/// 恢复也不能把它改成 `false`。
#[test]
fn reconnect_checkpoint_never_lifts_the_protection() {
    let mut c = Controller {
        selected: Some("mine".into()),
        redial_hold: true,
        ..Default::default()
    };
    let checkpoint = ReconnectCheckpoint::capture(&c);
    c.redial_hold = false;
    c.selected = Some("other".into());
    checkpoint.restore(&mut c);
    assert!(c.redial_hold);
    assert_eq!(c.selected.as_deref(), Some("mine"));
}
/// `TerminateAndReconnect` 只在本地 `clear()`，不会终止服务端会话；网络
/// 失败时旧 client、会话、账号必须整体退回，且不得重新认证。
#[tokio::test]
async fn redial_tick_rolls_back_a_failed_redial_after_local_clear() {
    let mock = crate::tests::Mock::new("direct");
    mock.script_sessions(vec![vec![crate::tests::session_json(
        "other",
        "203.0.113.11",
    )]]);
    let api = PortalClient::new(&mock.base).unwrap();
    api.login("test-user", "test-password").await.unwrap();
    let mut c = Controller {
        settings: Settings {
            // 打不通的本地端口：connect 必然以传输层错误失败。
            server: "http://127.0.0.1:9/lfradius/".into(),
            reconnect_mode: ReconnectMode::TerminateAndReconnect,
            ..Default::default()
        },
        api: Some(api),
        credential: Some(Credential::new("test-user".into(), "test-password".into())),
        account: Some(account("旧套餐")),
        selected: Some("mine".into()),
        missing: 2,
        missing_since: confirmed_missing_since(),
        network_state: NetworkState::Campus,
        network_observation: Some(NetworkState::Campus),
        paused: false,
        bound_network: Some(context("192.0.2.1")),
        current_network: Some(context("192.0.2.1")),
        ..Default::default()
    };
    c.resolve_network = Arc::new(|_| Ok(Some(context("192.0.2.1"))));
    c.redial_tick(|_| {}).await;
    assert_eq!(c.attempts, 0, "瞬时失败要清零重试计数");
    assert!(c.credential.is_some(), "凭据必须退回");
    assert!(c.api.is_some(), "旧后台 client 必须退回");
    assert_eq!(
        c.account.as_ref().map(|a| a.plan.as_str()),
        Some("旧套餐"),
        "账号信息不能被 clear 永久丢掉"
    );
    assert_eq!(c.selected.as_deref(), Some("mine"), "旧选中目标必须退回");
    assert_eq!(c.status, "offline", "轮询得出的会话状态要保留");
    assert!(
        c.loss.is_some(),
        "快照拍在轮询之后，这一轮得到的丢失结论不能被回滚抹掉"
    );
    assert!(
        c.message.contains("网络暂时不可用"),
        "回滚后的提示要说明失败原因：{}",
        c.message
    );
    assert_eq!(portal_auth_requests(&mock), 1, "只允许测试夹具的登录");
    assert!(
        mock.requests
            .lock()
            .unwrap()
            .iter()
            .all(|request| !request.contains("cmcc_login_value")),
        "失败的重拨不得发起 Portal 认证"
    );
}
/// 网卡解析失败属于环境问题，不能落进"认证被拒"分支：本地 clear 后必须
/// 按快照整体退回，不得永久暂停，也不得发出 Portal 认证请求。
#[tokio::test]
async fn redial_tick_treats_interface_failure_as_retryable() {
    let mock = crate::tests::Mock::new("direct");
    mock.script_sessions(vec![vec![crate::tests::session_json(
        "other",
        "203.0.113.11",
    )]]);
    let api = PortalClient::new(&mock.base).unwrap();
    api.login("test-user", "test-password").await.unwrap();
    let mut c = Controller {
        settings: Settings {
            // 与快照里的旧 client 同源：任何意外发出的重连请求都会记在
            // 这个 Mock 上，便于断言"没有发起认证"。
            server: mock.base.clone(),
            reconnect_mode: ReconnectMode::TerminateAndReconnect,
            probe_enabled: false,
            ..Default::default()
        },
        api: Some(api),
        credential: Some(Credential::new("test-user".into(), "test-password".into())),
        account: Some(account("旧套餐")),
        selected: Some("mine".into()),
        missing: 2,
        missing_since: confirmed_missing_since(),
        network_state: NetworkState::Campus,
        network_observation: Some(NetworkState::Campus),
        paused: false,
        bound_network: Some(context("192.0.2.1")),
        current_network: Some(context("192.0.2.1")),
        ..Default::default()
    };
    c.resolve_network = Arc::new(|_| Err("没有找到带 IPv4 和 MAC 的活动网卡".into()));
    c.redial_tick(|_| {}).await;
    assert!(!c.paused, "网卡暂时不可用不能暂停自动重拨");
    assert_eq!(c.attempts, 0, "可重试失败要清零连续失败计数");
    assert!(c.api.is_some(), "本地 clear 后必须退回旧后台 client");
    assert_eq!(c.selected.as_deref(), Some("mine"), "旧选中目标必须退回");
    assert_eq!(c.rows.len(), 1, "旧会话列表必须退回");
    assert_eq!(
        c.account.as_ref().map(|a| a.plan.as_str()),
        Some("旧套餐"),
        "账号信息不能被 clear 永久丢掉"
    );
    assert_eq!(c.status, "offline", "不能留下 connect() 的 error 状态");
    assert!(
        c.message.contains("网络暂时不可用"),
        "应说明是环境问题而不是认证被拒：{}",
        c.message
    );
    assert!(
        !c.message.contains("认证系统拒绝"),
        "网卡解析失败被误报成认证拒绝：{}",
        c.message
    );
    assert_eq!(portal_auth_requests(&mock), 1, "只允许测试夹具的登录");
    assert!(
        mock.requests
            .lock()
            .unwrap()
            .iter()
            .all(|request| !request.contains("cmcc_login_value")),
        "解析不到网卡时不得发起 Portal 认证"
    );
}
/// 成功绑定会话必须结束这一轮连续失败计数：否则三次成功后 `attempts`
/// 停在 3，下一次掉线会被 `attempts >= 3` 永久挡住。
#[tokio::test]
async fn successful_redial_resets_attempts_for_the_next_drop() {
    let mock = crate::tests::Mock::new("direct");
    // 解析出的源地址必须是本机真实可绑定的地址，`connect()` 才能在
    // 认证后用同一地址认领这条会话。
    mock.script_sessions(vec![vec![crate::tests::session_json("mine", "127.0.0.1")]]);
    let api = PortalClient::new(&mock.base).unwrap();
    api.login("test-user", "test-password").await.unwrap();
    let mut c = Controller {
        settings: Settings {
            server: mock.base.clone(),
            reconnect_mode: ReconnectMode::NewSession,
            probe_enabled: false,
            ..Default::default()
        },
        api: Some(api),
        credential: Some(Credential::new("test-user".into(), "test-password".into())),
        selected: Some("gone".into()),
        missing: 3,
        missing_since: confirmed_missing_since(),
        network_state: NetworkState::Campus,
        network_observation: Some(NetworkState::Campus),
        paused: false,
        bound_network: Some(context("127.0.0.1")),
        current_network: Some(context("127.0.0.1")),
        ..Default::default()
    };
    c.resolve_network = Arc::new(|_| Ok(Some(context("127.0.0.1"))));
    // 三轮"旧会话消失 → 重拨并按本机地址绑定"：旧实现每次成功都保留
    // 计数，第三次成功后 `attempts` 停在 3。
    for round in 1..=3 {
        c.selected = Some("gone".into());
        c.missing = 3;
        c.missing_since = confirmed_missing_since();
        c.network_state = NetworkState::Campus;
        c.last_attempt = None;
        c.redial_tick(|_| {}).await;
        assert_eq!(
            c.selected.as_deref(),
            Some("mine"),
            "第 {round} 轮应绑定到本机对应的新会话"
        );
        assert_eq!(c.attempts, 0, "第 {round} 轮成功后连续失败计数必须归零");
    }
    assert!(!c.paused);

    // 第四次掉线换成一个打不通的后台：必须真的发起重拨并走可重试分支，
    // 而不是在 `attempts >= 3` 处静默返回。
    c.settings.server = "http://127.0.0.1:9/lfradius/".into();
    c.selected = Some("gone".into());
    c.missing = 3;
    c.missing_since = confirmed_missing_since();
    c.network_state = NetworkState::Campus;
    c.last_attempt = None;
    c.redial_tick(|_| {}).await;
    assert_eq!(c.attempts, 0, "瞬时失败同样归零");
    assert!(c.credential.is_some(), "凭据必须退回");
    assert!(!c.paused, "瞬时失败不暂停");
    assert!(
        c.message.contains("网络暂时不可用"),
        "新的失败序列必须真的发起重拨：{}",
        c.message
    );
}
/// 网络自愈失败后的回滚不能抹掉刚发生的轮询失败证据，也不能吞掉旧会话。
#[tokio::test]
async fn retry_after_failure_restores_state_and_keeps_the_poll_failure_evidence() {
    let mut c = Controller {
        settings: Settings {
            server: "http://127.0.0.1:9/lfradius/".into(),
            reconnect_mode: ReconnectMode::NewSession,
            ..Default::default()
        },
        api: Some(PortalClient::new("http://127.0.0.1:9/lfradius/").unwrap()),
        credential: Some(Credential::new("test-user".into(), "test-password".into())),
        account: Some(account("旧套餐")),
        rows: vec![row("mine", 60, 0, 0)],
        selected: Some("mine".into()),
        paused: false,
        bound_network: Some(context("192.0.2.1")),
        current_network: Some(context("192.0.2.1")),
        ..Default::default()
    };
    c.resolve_network = Arc::new(|_| Ok(Some(context("192.0.2.1"))));
    c.redial_tick(|_| {}).await;
    assert_eq!(c.network_attempts, 1, "可重试失败要记一次自愈尝试");
    assert!(
        c.last_poll_failure.is_some(),
        "刚发生的传输层失败是证据，回滚不能抹掉"
    );
    assert!(c.api.is_some());
    assert_eq!(c.rows.len(), 1, "旧会话列表必须退回");
    assert_eq!(c.selected.as_deref(), Some("mine"));
    assert_eq!(c.account.as_ref().map(|a| a.plan.as_str()), Some("旧套餐"));
    assert!(c.credential.is_some());
    assert!(!c.paused);
    assert!(
        c.message.contains("正在按退避自动重连"),
        "失败提示不能被回滚成旧文案：{}",
        c.message
    );
}

// ---- 统一采集 / 流量结算（第一阶段）----

/// 统计 mock 上收到的 `onlinelog` 请求次数：这是"常规采集有几个来源"的直接证据。
fn onlinelog_requests(mock: &Mock) -> usize {
    mock.requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.contains("onlinelog"))
        .count()
}

/// 结算只在"有新采集结果"时发生：同一代数据不会被消费两次，
/// 采集变密也不会把结算变密。
#[tokio::test]
async fn rate_tick_settles_each_collected_epoch_once() {
    let mut c = Controller::default();
    c.settings.traffic_enabled = true;
    c.api = Some(PortalClient::new("http://127.0.0.1:1/").unwrap());
    c.rows = vec![row("acct-1", 60, 100, 1_000)];
    c.rows_epoch = 1;

    // 第一帧只建立基线，没有可算的区间。
    c.rate_tick();
    assert_eq!(c.rates_epoch, 1);
    assert!(c.latest_rates["acct-1"].sample_seconds.is_none());

    // 新的一代：计费时间 +60 秒，字节增长。
    c.rows = vec![row("acct-1", 120, 700, 6_000)];
    c.rows_epoch = 2;
    c.rate_tick();
    let rate = &c.latest_rates["acct-1"];
    assert_eq!(rate.sample_seconds, Some(60));
    assert_eq!(rate.download_bps, Some(5_000.0 / 60.0));
    assert_eq!(rate.upload_bps, Some(600.0 / 60.0));
    assert_eq!(c.rates_epoch, 2);

    // 内容变了但没经过采集（代数没变）：不结算，数值保持上一轮。
    c.rows = vec![row("acct-1", 180, 1_500, 12_000)];
    c.rate_tick();
    assert_eq!(c.rates_epoch, 2, "没有新采集结果就不该结算");
    assert_eq!(c.latest_rates["acct-1"].sample_seconds, Some(60));
    assert_eq!(c.latest_rates["acct-1"].download_bps, Some(5_000.0 / 60.0));
}

/// 关闭后台刷新时既不结算、也要清掉基线：否则恢复后的第一笔速率会跨过整段关闭期，
/// 算出一个"最近几小时的平均值"当成当前速率。
#[tokio::test]
async fn rate_tick_respects_disabled_policy() {
    let mut c = Controller::default();
    c.settings.traffic_enabled = true;
    c.api = Some(PortalClient::new("http://127.0.0.1:1/").unwrap());
    c.rows = vec![row("acct-1", 60, 100, 1_000)];
    c.rows_epoch = 7;
    // 关闭前留下的样本：计费基线 + 一条已经算出来的速率。
    c.accounting.update(&c.rows);
    c.latest_rates.insert(
        "acct-1".into(),
        Rate {
            upload_bps: Some(1.0),
            download_bps: Some(2.0),
            sample_seconds: Some(60),
        },
    );
    c.rates_epoch = 6;

    c.settings.refresh_policy = crate::settings::RefreshPolicy::Disabled;
    c.rate_tick();

    assert!(c.latest_rates.is_empty(), "关闭后不该留着旧速率");
    assert_eq!(c.rates_epoch, c.rows_epoch, "关闭期间攒下的代数不补结算");

    // 幂等：关着的状态下反复调用也不产出任何速率。
    c.rate_tick();
    assert!(c.latest_rates.is_empty());
    assert_eq!(c.rates_epoch, c.rows_epoch);
}

/// 未登录后台时不结算：没有 `api` 就没有会话数据可言。
#[tokio::test]
async fn rate_tick_without_backend_does_nothing() {
    let mut c = Controller::default();
    c.settings.traffic_enabled = true;
    c.rows = vec![row("acct-1", 60, 100, 1_000)];
    c.rows_epoch = 4;

    c.rate_tick();
    assert_eq!(c.rates_epoch, 0);
    assert!(c.latest_rates.is_empty());
}

/// 常规采集只有一个来源：`redial_tick` 每次加一次请求，`rate_tick` 一次都不发。
#[tokio::test]
async fn only_the_collect_tick_requests_sessions() {
    let mock = Mock::new("direct");
    mock.script_sessions(vec![
        vec![],
        vec![session_json("acct-1", "192.0.2.2")],
        vec![session_json("acct-1", "192.0.2.2")],
    ]);
    let settings = Settings {
        server: mock.base.clone(),
        traffic_enabled: true,
        ..Default::default()
    };
    let mut c = Controller::new(settings);
    c.connect(
        Credential::new("test-user".into(), "secret".into()),
        "",
        true,
        |_| {},
    )
    .await
    .expect("mock 后台应接受后台登录");
    // 连接事务自己查两次：登录后台取 baseline、认证后再取一次。这属于事务内请求，
    // 不属于常规采集，合并 Worker 时保持原样。
    let after_connect = onlinelog_requests(&mock);
    assert_eq!(after_connect, 2);

    c.redial_tick(|_| {}).await;
    assert_eq!(
        onlinelog_requests(&mock),
        after_connect + 1,
        "常规采集每次只发一次 onlinelog"
    );

    c.rate_tick();
    assert_eq!(
        onlinelog_requests(&mock),
        after_connect + 1,
        "流量结算不得发起自己的采集请求"
    );
    assert_eq!(c.rates_epoch, c.rows_epoch, "结算要认下这一代数据");
}

/// 采集失败不覆盖最后一次有效数据、不算一代新数据、也不推进掉线计数。
#[tokio::test]
async fn failed_collection_keeps_last_rows_and_epoch() {
    let settings = Settings {
        // 端口 1 上没有监听者，连接会被立刻拒绝，不需要等超时。
        server: "http://127.0.0.1:1/".into(),
        traffic_enabled: true,
        ..Default::default()
    };
    let mut c = Controller::new(settings);
    c.api = Some(PortalClient::new("http://127.0.0.1:1/").unwrap());
    c.rows = vec![row("acct-1", 60, 100, 1_000)];
    c.selected = Some("acct-1".into());
    c.rows_epoch = 3;
    c.rates_epoch = 3;

    c.redial_tick(|_| {}).await;
    assert_eq!(c.rows.len(), 1, "失败不能清空最后一次有效数据");
    assert_eq!(c.rows_epoch, 3, "失败的采集不算一代新数据");
    assert_eq!(c.missing, 0, "请求失败不能推进缺失计数");
    assert!(c.last_poll_failure.is_some(), "传输层失败要留证据");
}

/// 会话消失再出现时不会把两条会话的计数器混算。
#[tokio::test]
async fn rate_settlement_does_not_mix_sessions() {
    let mut c = Controller::default();
    c.settings.traffic_enabled = true;
    c.api = Some(PortalClient::new("http://127.0.0.1:1/").unwrap());
    c.rows = vec![row("a", 60, 100, 1_000), row("b", 30, 50, 500)];
    c.rows_epoch = 1;
    c.rate_tick();

    c.rows = vec![row("b", 90, 350, 3_500)];
    c.rows_epoch = 2;
    c.rate_tick();

    assert!(!c.latest_rates.contains_key("a"), "消失的会话不该留着速率");
    let b = &c.latest_rates["b"];
    assert_eq!(b.sample_seconds, Some(60));
    assert_eq!(b.download_bps, Some(3_000.0 / 60.0));
    assert_eq!(b.upload_bps, Some(300.0 / 60.0));
}

/// 手动刷新仍然立即结算，且不会被下一次定时结算重复消费。
#[tokio::test]
async fn manual_refresh_settles_and_consumes_the_epoch() {
    let mock = Mock::new("direct");
    mock.script_sessions(vec![
        vec![],
        vec![session_json("acct-1", "192.0.2.2")],
        vec![session_json("acct-1", "192.0.2.2")],
    ]);
    let settings = Settings {
        server: mock.base.clone(),
        traffic_enabled: true,
        ..Default::default()
    };
    let mut c = Controller::new(settings);
    c.connect(
        Credential::new("test-user".into(), "secret".into()),
        "",
        true,
        |_| {},
    )
    .await
    .expect("mock 后台应接受后台登录");

    let before = onlinelog_requests(&mock);
    c.refresh().await.expect("手动刷新应成功");
    assert_eq!(
        onlinelog_requests(&mock),
        before + 1,
        "手动刷新保留自己的请求"
    );
    assert_eq!(c.rates_epoch, c.rows_epoch, "手动刷新要认下这一代数据");

    // 定时结算没有新数据可算，不应该把刚结算的结果清成空速率。
    let settled = c.rates_epoch;
    c.rate_tick();
    assert_eq!(c.rates_epoch, settled);
}

// ---- 第一阶段收尾：基线生命周期、配置同步、采集健康 ----

/// 从 Disabled 恢复时不能用关闭前的基线：关闭期的累计字节必须被排除，
/// 第一笔速率只能从"恢复后的新基线"算起。
#[tokio::test]
async fn resuming_after_disabled_starts_a_fresh_baseline() {
    let mut c = Controller::default();
    c.settings.traffic_enabled = true;
    c.api = Some(PortalClient::new("http://127.0.0.1:1/").unwrap());
    // 关闭前：第 60 秒的样本已经建立基线。
    c.rows = vec![row("acct-1", 60, 100, 1_000)];
    c.rows_epoch = 1;
    c.rate_tick();
    assert_eq!(c.rates_epoch, 1);

    // 关闭：基线被清掉，期间攒下的代数不补结算。
    c.settings.refresh_policy = crate::settings::RefreshPolicy::Disabled;
    c.rows_epoch = 2;
    c.rate_tick();
    assert!(c.latest_rates.is_empty());
    assert_eq!(c.rates_epoch, c.rows_epoch);

    // 关闭期里会话又跑了一小时：恢复时必须从这里重新起算，而不是拿 60 秒那次做差。
    let mut next = c.settings.clone();
    next.refresh_policy = crate::settings::RefreshPolicy::OneMinute;
    c.rows = vec![row("acct-1", 3_660, 100_000, 1_000_000)];
    c.rows_epoch = 3;
    c.apply_settings(next);
    assert_eq!(c.rates_epoch, c.rows_epoch, "恢复时重建基线");
    assert!(
        c.latest_rates
            .values()
            .all(|rate| rate.sample_seconds.is_none()),
        "建基线不等于一次有效结算"
    );

    // 下一份采集（+60 秒）才产出速率，区间是 60 秒而不是一小时。
    c.rows = vec![row("acct-1", 3_720, 103_600, 1_006_000)];
    c.rows_epoch = 4;
    c.rate_tick();
    let rate = &c.latest_rates["acct-1"];
    assert_eq!(rate.sample_seconds, Some(60));
    assert_eq!(rate.download_bps, Some(6_000.0 / 60.0));
    assert_eq!(rate.upload_bps, Some(3_600.0 / 60.0));
}

/// 关掉流量统计同样要清基线：重新打开应当从头采样，而不是把关闭期算进来。
#[tokio::test]
async fn disabling_traffic_clears_baseline() {
    let mut c = Controller::default();
    c.settings.traffic_enabled = true;
    c.api = Some(PortalClient::new("http://127.0.0.1:1/").unwrap());
    c.rows = vec![row("acct-1", 60, 100, 1_000)];
    c.rows_epoch = 5;
    c.rate_tick();
    assert_eq!(c.rates_epoch, 5);

    let mut next = c.settings.clone();
    next.traffic_enabled = false;
    c.apply_settings(next);
    assert!(c.latest_rates.is_empty());
    assert_eq!(c.rates_epoch, c.rows_epoch);

    // 关着的状态下定时结算也不会把旧样本捡回来。
    c.rows_epoch = 6;
    c.rate_tick();
    assert!(c.latest_rates.is_empty());
}

/// 连接成功即建立基线：下一轮结算就能出速率，不用再等满两轮。
#[tokio::test]
async fn connect_seeds_rate_baseline() {
    let mock = Mock::new("direct");
    mock.script_sessions(vec![vec![], vec![session_json("acct-1", "192.0.2.2")]]);
    let settings = Settings {
        server: mock.base.clone(),
        traffic_enabled: true,
        ..Default::default()
    };
    let mut c = Controller::new(settings);
    c.connect(
        Credential::new("test-user".into(), "secret".into()),
        "",
        true,
        |_| {},
    )
    .await
    .expect("mock 后台应接受后台登录");

    assert_eq!(c.rates_epoch, c.rows_epoch, "连接后基线已就绪");
    assert!(
        c.latest_rates
            .values()
            .all(|rate| rate.sample_seconds.is_none()),
        "建基线不产出速率"
    );

    // 第一次定时结算就能算出区间（60 秒），不需要再等一轮。
    c.rows = vec![row("acct-1", 120, 2_024, 3_048)];
    c.rows_epoch = c.rows_epoch.wrapping_add(1);
    c.rate_tick();
    assert_eq!(c.latest_rates["acct-1"].sample_seconds, Some(60));
}

/// 丢掉单条会话的速率与基线后，同一个 id 再出现时从头采样，不做跨期差分。
#[test]
fn forget_session_rate_drops_entry_and_baseline() {
    let mut c = Controller::default();
    c.latest_rates.insert(
        "a".into(),
        Rate {
            upload_bps: Some(1.0),
            download_bps: Some(2.0),
            sample_seconds: Some(60),
        },
    );
    c.accounting.update(&[row("a", 60, 100, 1_000)]);

    c.forget_session_rate("a");
    assert!(!c.latest_rates.contains_key("a"), "速率快照要一起丢");

    let rates = c.accounting.update(&[row("a", 120, 700, 6_000)]);
    assert!(
        rates["a"].sample_seconds.is_none(),
        "基线已丢弃，重新采样不该算出旧区间的速率"
    );
}

/// 下线确认后立刻清掉该会话的速率条目（System 凭证模式不会走 clear()）。
#[tokio::test]
async fn disconnect_clears_rate_entry() {
    let mock = Mock::new("direct");
    mock.script_sessions(vec![
        vec![],
        vec![session_json("acct-1", "192.0.2.2")],
        // disconnect_id 先查一次列表，确认目标还在。
        vec![session_json("acct-1", "192.0.2.2")],
        // 下线后的确认查询：目标已消失。
        vec![],
    ]);
    let settings = Settings {
        server: mock.base.clone(),
        traffic_enabled: true,
        credential_store: CredentialStore::System,
        ..Default::default()
    };
    let mut c = Controller::new(settings);
    c.connect(
        Credential::new("test-user".into(), "secret".into()),
        "",
        true,
        |_| {},
    )
    .await
    .expect("mock 后台应接受后台登录");
    // backend-only 登录不会自动绑定会话（`outcome` 为空），这里显式选中唯一一条。
    c.select("acct-1").expect("应能选中在线会话");
    let id = c.selected.clone().expect("应绑定到唯一会话");

    // 造一条已算出的速率。
    c.rows = vec![row(&id, 120, 2_024, 3_048)];
    c.rows_epoch = c.rows_epoch.wrapping_add(1);
    c.rate_tick();
    assert!(c.latest_rates[&id].sample_seconds.is_some());

    c.disconnect(&id).await.expect("下线应成功");
    assert!(!c.latest_rates.contains_key(&id), "下线后不该留着它的速率");
    assert!(c.api.is_some(), "System 凭证模式下线不清本地客户端");
}

/// 采集健康状态：只有成功采集才刷新时间；停滞不等于离线，也不改认证结论。
#[tokio::test]
async fn collect_age_only_tracks_successful_collections() {
    let mut c = Controller {
        api: Some(PortalClient::new("http://127.0.0.1:1/").unwrap()),
        rows: vec![row("acct-1", 60, 100, 1_000)],
        selected: Some("acct-1".into()),
        status: "session_online".into(),
        ..Default::default()
    };
    assert!(
        c.snapshot().collect_age_ms.is_none(),
        "还没采集过就没有新鲜度可言"
    );

    // 采集失败：不刷新时间、不标停滞、不推进掉线次数、不改在线状态。
    c.redial_tick(|_| {}).await;
    let failed = c.snapshot();
    assert!(failed.collect_age_ms.is_none(), "失败不能刷新采集时间");
    assert!(!failed.collector_stalled);
    assert_eq!(c.missing, 0);
    assert_eq!(failed.status, "session_online");

    // 超过阈值：标停滞，但会话与认证结论保持最后一次确认的结果。
    c.collect_clock
        .set(Some(Instant::now() - Duration::from_secs(31)));
    let stalled = c.snapshot();
    assert!(stalled.collector_stalled);
    assert!(stalled.collect_age_ms.is_some_and(|age| age >= 31_000));
    assert!(stalled.authenticated, "停滞不等于未认证");
    assert_eq!(stalled.status, "session_online");
    assert_eq!(
        stalled.sessions.len(),
        1,
        "停滞期间照旧展示最后一次确认的会话"
    );

    // 采集恢复后立刻清除停滞标记。
    c.collect_clock.set(Some(Instant::now()));
    assert!(!c.snapshot().collector_stalled);
}

/// 登出后不再有"数据陈旧"可言：快照不暴露新鲜度。
#[test]
fn snapshot_hides_collect_age_after_logout() {
    let mut c = Controller {
        api: Some(PortalClient::new("http://127.0.0.1:1/").unwrap()),
        ..Default::default()
    };
    c.collect_clock
        .set(Some(Instant::now() - Duration::from_secs(600)));
    assert!(c.snapshot().collector_stalled, "前置条件：已登录且数据很旧");

    c.forget();
    let snapshot = c.snapshot();
    assert!(snapshot.collect_age_ms.is_none());
    assert!(!snapshot.collector_stalled);
}

/// 关闭后台刷新只停结算，采集照常：5 秒链路继续拉列表并推进代数。
#[tokio::test]
async fn disabled_policy_keeps_collecting() {
    let mock = Mock::new("direct");
    mock.script_sessions(vec![vec![], vec![session_json("acct-1", "192.0.2.2")]]);
    let settings = Settings {
        server: mock.base.clone(),
        refresh_policy: crate::settings::RefreshPolicy::Disabled,
        ..Default::default()
    };
    let mut c = Controller::new(settings);
    let client = PortalClient::new(&mock.base).unwrap();
    client.login("test-user", "secret").await.unwrap();
    c.api = Some(client);

    let before = onlinelog_requests(&mock);
    c.redial_tick(|_| {}).await;
    assert_eq!(
        onlinelog_requests(&mock),
        before + 1,
        "策略关闭时采集 worker 照常请求"
    );
    assert_eq!(c.rows_epoch, 1, "采集成功仍然推进代数");

    // 结算侧保持不动，并把代数追平，避免恢复后补算关闭期的数据。
    c.rate_tick();
    assert_eq!(c.rates_epoch, c.rows_epoch);
    assert!(c.latest_rates.is_empty());
}

// ---- 手动刷新与流量结算解耦 ----

/// 建一个只有后台客户端、没有会话状态的控制器，用于"手动刷新"用例。
/// 会话数据全部由 mock 的 `script_sessions` 提供，测试只关心 refresh 的产出。
async fn controller_for_refresh(
    mock: &Mock,
    traffic_enabled: bool,
    refresh_policy: crate::settings::RefreshPolicy,
) -> Controller {
    let settings = Settings {
        server: mock.base.clone(),
        traffic_enabled,
        refresh_policy,
        ..Default::default()
    };
    let mut c = Controller::new(settings);
    c.connect(
        Credential::new("test-user".into(), "secret".into()),
        "",
        true,
        |_| {},
    )
    .await
    .expect("mock 后台应接受后台登录");
    c
}

/// Enabled + 流量统计开启：手动刷新仍然立即结算并发布速率。
#[tokio::test]
async fn manual_refresh_settles_immediately_when_enabled() {
    let mock = Mock::new("direct");
    mock.script_sessions(vec![
        vec![],
        vec![session_json("acct-1", "192.0.2.2")],
        vec![session_json_counters(
            "acct-1",
            "192.0.2.2",
            120,
            2_024,
            3_048,
        )],
    ]);
    let mut c =
        controller_for_refresh(&mock, true, crate::settings::RefreshPolicy::OneMinute).await;
    // 连接时已用 60 秒那帧建立基线，手动刷新拿到 120 秒那帧，区间正好 60 秒。
    c.refresh().await.expect("手动刷新应成功");

    let rate = &c.latest_rates["acct-1"];
    assert_eq!(rate.sample_seconds, Some(60));
    assert_eq!(rate.download_bps, Some(1_000.0 / 60.0));
    assert_eq!(rate.upload_bps, Some(1_000.0 / 60.0));
    assert_eq!(c.rates_epoch, c.rows_epoch, "手动刷新消费了这一代数据");
}

/// Disabled + 流量统计开启：手动刷新照样取数据，但不发布速率、也不留基线。
#[tokio::test]
async fn manual_refresh_does_not_publish_rates_when_disabled() {
    let mock = Mock::new("direct");
    mock.script_sessions(vec![
        vec![],
        vec![session_json("acct-1", "192.0.2.2")],
        vec![session_json_counters(
            "acct-1",
            "192.0.2.2",
            120,
            2_024,
            3_048,
        )],
    ]);
    let mut c = controller_for_refresh(&mock, true, crate::settings::RefreshPolicy::Disabled).await;
    c.refresh().await.expect("关闭结算不影响手动刷新");

    assert_eq!(c.rows.len(), 1, "会话数据仍然更新");
    assert!(c.latest_rates.is_empty(), "关闭态下不发布任何速率");
    assert_eq!(c.rates_epoch, c.rows_epoch);

    // 没有留下可结算的基线：拿一份更晚的样本做差分只会得到"等待计费更新"。
    let rates = c.accounting.update(&[row("acct-1", 180, 9_000, 9_000)]);
    assert!(
        rates["acct-1"].sample_seconds.is_none(),
        "手动刷新不得在关闭态留下长期基线"
    );
}

/// Disabled 下连续两次手动刷新：第二次也不许拿第一次的样本算出速率。
/// 这是改造前真实的漏点（旧实现在这里会发布一个 60 秒区间的速率）。
#[tokio::test]
async fn repeated_manual_refresh_while_disabled_never_publishes_rates() {
    let mock = Mock::new("direct");
    mock.script_sessions(vec![
        vec![],
        vec![session_json("acct-1", "192.0.2.2")],
        vec![session_json_counters(
            "acct-1",
            "192.0.2.2",
            120,
            2_024,
            3_048,
        )],
        vec![session_json_counters(
            "acct-1",
            "192.0.2.2",
            180,
            3_024,
            4_048,
        )],
    ]);
    let mut c = controller_for_refresh(&mock, true, crate::settings::RefreshPolicy::Disabled).await;

    c.refresh().await.expect("第一次手动刷新应成功");
    assert!(c.latest_rates.is_empty());
    c.refresh().await.expect("第二次手动刷新应成功");
    assert!(c.latest_rates.is_empty(), "连续刷新也不能发布速率");

    let rates = c.accounting.update(&[row("acct-1", 240, 9_000, 9_000)]);
    assert!(
        rates["acct-1"].sample_seconds.is_none(),
        "两次刷新都没留基线"
    );
}

/// 流量统计关闭时，手动刷新即使策略开启也不能发布速率。
#[tokio::test]
async fn manual_refresh_publishes_nothing_when_traffic_disabled() {
    let mock = Mock::new("direct");
    mock.script_sessions(vec![
        vec![],
        vec![session_json("acct-1", "192.0.2.2")],
        vec![session_json_counters(
            "acct-1",
            "192.0.2.2",
            120,
            2_024,
            3_048,
        )],
    ]);
    let mut c =
        controller_for_refresh(&mock, false, crate::settings::RefreshPolicy::OneMinute).await;
    c.refresh().await.expect("手动刷新应成功");

    assert_eq!(c.rows.len(), 1);
    assert!(c.latest_rates.is_empty(), "流量统计关闭时不发布速率");
}

// ---- 第二阶段：锁外采集的提交校验 ----

/// 只比较会话 id：`OnlineSession` 没有 `PartialEq`，而这些用例关心的就是
/// "哪一代会话被写进去了"。
fn ids(rows: &[OnlineSession]) -> Vec<String> {
    rows.iter().map(|row| row.radacctid.clone()).collect()
}

/// 旧请求晚于新连接返回：整份丢弃，不能把旧会话写回新连接。
#[tokio::test]
async fn stale_collection_cannot_overwrite_a_new_connection() {
    let mock = Mock::new("direct");
    mock.script_sessions(vec![
        vec![],
        vec![session_json("acct-1", "192.0.2.2")],
        vec![session_json("acct-old", "192.0.2.9")],
    ]);
    let mut c =
        controller_for_refresh(&mock, false, crate::settings::RefreshPolicy::OneMinute).await;

    // 票据先领出去，请求在"路上"；此时用户重新登录（内部 clear → 代次 +1）。
    let ticket = c.begin_collect().expect("需要后台客户端");
    let result = Controller::collect(&ticket).await;
    c.clear();
    c.rows = vec![row("fresh", 10, 10, 10)];

    c.finish_session_collect(ticket, result, |_| {}).await;
    assert_eq!(c.rows.len(), 1);
    assert_eq!(c.rows[0].radacctid, "fresh", "旧响应不能覆盖新连接");
}

/// 下线期间返回的响应不能重新写入会话数据。
#[tokio::test]
async fn collection_returning_after_logout_is_discarded() {
    let mock = Mock::new("direct");
    mock.script_sessions(vec![
        vec![],
        vec![session_json("acct-1", "192.0.2.2")],
        vec![session_json("acct-1", "192.0.2.2")],
    ]);
    let mut c =
        controller_for_refresh(&mock, false, crate::settings::RefreshPolicy::OneMinute).await;

    let ticket = c.begin_collect().expect("需要后台客户端");
    let result = Controller::collect(&ticket).await;
    c.forget();

    let snapshot = c
        .finish_manual_refresh(ticket, result)
        .expect("过期结果是静默丢弃")
        .into_snapshot();
    assert!(c.rows.is_empty(), "下线后不能重新写入 rows");
    assert!(!snapshot.authenticated);
}

/// 两个采集乱序返回：旧结果不能覆盖已经提交的新结果。
#[tokio::test]
async fn out_of_order_collections_keep_the_newest_rows() {
    let mock = Mock::new("direct");
    mock.script_sessions(vec![
        vec![],
        vec![session_json("acct-1", "192.0.2.2")],
        vec![session_json("old", "192.0.2.2")],
        vec![session_json("new", "192.0.2.2")],
    ]);
    let mut c =
        controller_for_refresh(&mock, false, crate::settings::RefreshPolicy::OneMinute).await;

    let first = c.begin_collect().expect("需要后台客户端");
    let first_result = Controller::collect(&first).await;
    let second = c.begin_collect().expect("需要后台客户端");
    let second_result = Controller::collect(&second).await;

    // 新的先提交，旧的后到。
    c.finish_manual_refresh(second, second_result)
        .expect("新结果应提交");
    let applied = c.rows.clone();
    assert_eq!(applied[0].radacctid, "new");

    c.finish_manual_refresh(first, first_result)
        .expect("旧结果是静默丢弃");
    assert_eq!(ids(&c.rows), ids(&applied), "旧结果不能覆盖新结果");
}

/// Reload 改了后台地址后，旧配置下发出的请求不能再提交。
#[tokio::test]
async fn collection_started_before_reload_is_discarded() {
    let mock = Mock::new("direct");
    mock.script_sessions(vec![
        vec![],
        vec![session_json("acct-1", "192.0.2.2")],
        vec![session_json("acct-1", "192.0.2.2")],
    ]);
    let mut c =
        controller_for_refresh(&mock, false, crate::settings::RefreshPolicy::OneMinute).await;
    let before = c.rows.clone();

    let ticket = c.begin_collect().expect("需要后台客户端");
    let result = Controller::collect(&ticket).await;

    let mut next = c.settings.clone();
    next.server = "http://127.0.0.1:9/lfradius/".into();
    c.apply_settings(next);

    c.finish_session_collect(ticket, result, |_| {}).await;
    assert_eq!(
        ids(&c.rows),
        ids(&before),
        "改后台地址后旧请求的结果不能写回"
    );
}

/// connect 失败回滚期间，早先发出的采集结果不能覆盖回滚后的状态。
#[tokio::test]
async fn connect_rollback_is_not_overwritten_by_in_flight_collection() {
    let mock = Mock::new("direct");
    mock.script_sessions(vec![
        vec![],
        vec![session_json("acct-1", "192.0.2.2")],
        vec![session_json("acct-old", "192.0.2.9")],
    ]);
    let mut c =
        controller_for_refresh(&mock, false, crate::settings::RefreshPolicy::OneMinute).await;

    let ticket = c.begin_collect().expect("需要后台客户端");
    let result = Controller::collect(&ticket).await;

    // 连接失败（端口 1 立即拒连），事务内部会回滚/清理。
    let mut next = c.settings.clone();
    next.server = "http://127.0.0.1:1/".into();
    c.apply_settings(next);
    let _ = c
        .connect(
            Credential::new("test-user".into(), "secret".into()),
            "",
            true,
            |_| {},
        )
        .await;
    let after_rollback = c.rows.clone();

    c.finish_session_collect(ticket, result, |_| {}).await;
    assert_eq!(
        ids(&c.rows),
        ids(&after_rollback),
        "回滚后的状态不能被在途结果改写"
    );
}

/// 手动刷新与常规采集先后提交：只有最新那一代被结算，accounting 不会算两遍。
#[tokio::test]
async fn collection_and_manual_refresh_do_not_double_settle() {
    let mock = Mock::new("direct");
    mock.script_sessions(vec![
        vec![],
        vec![session_json("acct-1", "192.0.2.2")],
        vec![session_json_counters(
            "acct-1",
            "192.0.2.2",
            120,
            2_024,
            3_048,
        )],
        vec![session_json_counters(
            "acct-1",
            "192.0.2.2",
            180,
            3_024,
            4_048,
        )],
    ]);
    let mut c =
        controller_for_refresh(&mock, true, crate::settings::RefreshPolicy::OneMinute).await;

    let first = c.begin_collect().expect("需要后台客户端");
    let first_result = Controller::collect(&first).await;
    let second = c.begin_collect().expect("需要后台客户端");
    let second_result = Controller::collect(&second).await;

    c.finish_manual_refresh(second, second_result)
        .expect("新结果应结算");
    let settled_epoch = c.rates_epoch;
    let settled_rate = c.latest_rates["acct-1"].clone();

    c.finish_manual_refresh(first, first_result)
        .expect("旧结果是静默丢弃");
    assert_eq!(c.rates_epoch, settled_epoch, "旧结果不能触发第二次结算");
    assert_eq!(
        c.latest_rates["acct-1"].sample_seconds,
        settled_rate.sample_seconds
    );
}

/// 网卡解析失败不能被当成认证失败：请求照发、结果照旧提交。
#[tokio::test]
async fn interface_failure_is_not_an_auth_failure() {
    let mock = Mock::new("direct");
    mock.script_sessions(vec![
        vec![],
        vec![session_json("acct-1", "192.0.2.2")],
        vec![session_json("acct-1", "192.0.2.2")],
    ]);
    let mut c =
        controller_for_refresh(&mock, true, crate::settings::RefreshPolicy::OneMinute).await;
    c.resolve_network = Arc::new(|_| Err("没有找到带 IPv4 和 MAC 的活动网卡".into()));

    let ticket = c.begin_collect().expect("需要后台客户端");
    let result = Controller::collect(&ticket).await;
    assert!(
        result.network.is_err(),
        "解析失败原样带回，不升级成 AppError"
    );
    c.finish_session_collect(ticket, result, |_| {}).await;

    assert_eq!(c.rows.len(), 1, "解析失败不影响会话数据");
    assert!(
        c.current_network.is_none(),
        "地址未知：不能参与被挤下线判定"
    );
    assert!(c.loss.is_none());
    // backend-only 登录本来就没有绑定会话，状态仍是 `backend`：解析失败既没有
    // 把它改成 offline，也没有把它改成 error。
    assert_eq!(c.status, "backend");
    assert_eq!(c.missing, 0, "解析失败不能推进掉线计数");
    assert_eq!(c.attempts, 0, "解析失败不能触发认证重试");
}

/// HTTP 错误原样传播，并留下"连接异常"的证据。
#[tokio::test]
async fn http_failure_propagates_and_marks_poll_failure() {
    let settings = Settings {
        server: "http://127.0.0.1:1/lfradius/".into(),
        ..Default::default()
    };
    let mut c = Controller::new(settings);
    c.api = Some(PortalClient::new("http://127.0.0.1:1/lfradius/").unwrap());
    c.resolve_network = Arc::new(|_| Ok(None));

    let ticket = c.begin_collect().expect("需要后台客户端");
    let result = Controller::collect(&ticket).await;
    let error = c
        .finish_manual_refresh(ticket, result)
        .expect_err("请求失败必须把错误交回调用方");
    assert!(matches!(error, AppError::Network(_) | AppError::Timeout(_)));
    assert!(c.last_poll_failure.is_some(), "传输层失败要留证据");
}

/// 网卡解析超过 2 秒就放弃等待，返回超时而不是拖住调用方。
///
/// 不用 `start_paused`：mock 后台是真线程 + 真 IO，暂停时钟会让 HTTP 自己先超时。
#[tokio::test]
async fn slow_interface_resolution_times_out() {
    let mock = Mock::new("direct");
    mock.script_sessions(vec![vec![], vec![session_json("acct-1", "192.0.2.2")]]);
    let mut c =
        controller_for_refresh(&mock, false, crate::settings::RefreshPolicy::OneMinute).await;
    c.resolve_network = Arc::new(|_| {
        // 刚好超过 2 秒阈值，测试结束时阻塞线程也差不多跑完。
        std::thread::sleep(Duration::from_millis(2_300));
        Ok(None)
    });

    let ticket = c.begin_collect().expect("需要后台客户端");
    let result = Controller::collect(&ticket).await;
    match &result.network {
        Err(reason) => assert!(reason.contains("超时"), "{reason}"),
        Ok(_) => panic!("阻塞的解析必须被判成超时"),
    }
    // 解析超时不影响这次请求本身。
    assert!(result.rows.is_ok(), "解析超时不该拦掉会话查询");
}

/// 停滞阈值的边界：29 秒不标，整 30 秒就标。
#[test]
fn collect_stall_boundary_is_thirty_seconds() {
    let clock = CollectClock::default();
    clock.set(Some(Instant::now() - Duration::from_secs(29)));
    let (age, stalled) = clock.health(true);
    assert!(age.unwrap() >= 29_000);
    assert!(!stalled);

    clock.set(Some(Instant::now() - COLLECT_STALL));
    assert!(clock.health(true).1, "恰好 30 秒即视为停滞");
    assert_eq!(clock.health(false), (None, false), "未认证不报陈旧");
}

// ---- 第二阶段：锁外 IO 与快照新鲜度 ----

/// 采集在跑的时候控制器锁必须是空的：只读 IPC 不该排在一个 10 秒超时后面。
#[tokio::test]
async fn controller_lock_stays_free_while_collection_is_in_flight() {
    let mock = Mock::new("direct");
    mock.script_sessions(vec![
        vec![],
        vec![session_json("acct-1", "192.0.2.2")],
        vec![session_json("acct-1", "192.0.2.2")],
    ]);
    let settings = Settings {
        server: mock.base.clone(),
        ..Default::default()
    };
    let mut controller = Controller::new(settings);
    controller
        .connect(
            Credential::new("test-user".into(), "secret".into()),
            "",
            true,
            |_| {},
        )
        .await
        .expect("mock 后台应接受后台登录");
    // 用一个明显慢的网卡解析占住"锁外"这一段。
    controller.resolve_network = Arc::new(|_| {
        std::thread::sleep(Duration::from_millis(1_500));
        Ok(None)
    });
    let state = Arc::new(crate::daemon::State::new(controller));

    let tick_state = state.clone();
    let tick = tokio::spawn(async move { tick_state.session_tick().await });

    // 采集还在解析网卡：这段时间里取锁必须立刻成功。
    let acquired = tokio::time::timeout(Duration::from_millis(500), state.lock()).await;
    assert!(acquired.is_ok(), "采集期间不该占着控制器锁");
    drop(acquired);
    tick.await.expect("采集任务应正常结束");
}

/// 心跳与"谁在发布快照"无关：不再有新快照，读路径也要给出实时年龄。
#[tokio::test]
async fn status_snapshot_recomputes_collect_age_at_read_time() {
    let c = Controller {
        api: Some(PortalClient::new("http://127.0.0.1:1/").unwrap()),
        ..Default::default()
    };
    c.collect_clock.set(Some(Instant::now()));
    let state = crate::daemon::State::new(c);

    let fresh = state.snapshot();
    assert!(!fresh.collector_stalled);
    assert!(fresh.collect_age_ms.is_some_and(|age| age < 1_000));

    // 不发布新快照，只把心跳拨回 31 秒前。
    state
        .clock()
        .set(Some(Instant::now() - Duration::from_secs(31)));
    let stale = state.snapshot();
    assert!(stale.collector_stalled, "停滞必须在读的时候算出来");
    assert!(stale.collect_age_ms.is_some_and(|age| age >= 31_000));
    assert!(stale.authenticated, "停滞不等于离线");
    assert_eq!(stale.status, fresh.status);
    assert_eq!(stale.sessions.len(), fresh.sessions.len());

    // 采集恢复：同一个共享心跳刷新后立刻不再陈旧。
    state.clock().set(Some(Instant::now()));
    assert!(!state.snapshot().collector_stalled);
}

/// 登出后不暴露"数据陈旧"。
#[tokio::test]
async fn status_snapshot_hides_staleness_when_logged_out() {
    let c = Controller::default();
    c.collect_clock
        .set(Some(Instant::now() - Duration::from_secs(600)));
    let state = crate::daemon::State::new(c);

    let snapshot = state.snapshot();
    assert!(!snapshot.authenticated);
    assert!(snapshot.collect_age_ms.is_none());
    assert!(!snapshot.collector_stalled);
}

/// 被取消的采集任务不会把控制器锁永久占住。
#[tokio::test]
async fn cancelled_collection_does_not_keep_the_lock() {
    let state = Arc::new(crate::daemon::State::new(Controller::default()));
    let holder = state.clone();
    let (entered, wait) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        let _guard = holder.lock().await;
        let _ = entered.send(());
        // 卡住不放手，模拟一个被取消前的长任务。
        std::future::pending::<()>().await;
    });
    wait.await.expect("持锁任务应先拿到锁");
    task.abort();
    let _ = task.await;

    let acquired = tokio::time::timeout(Duration::from_secs(1), state.lock()).await;
    assert!(acquired.is_ok(), "任务取消后锁必须能重新拿到");
}

// ---- 收尾：下线 / 重拨使旧票据失效、手动刷新 single-flight、刷新响应语义 ----

/// 下线期间在途的采集结果不能回来把会话写活。
///
/// 真实顺序：领票 → 请求在途 → 用户下线成功 → 旧结果返回。下线是显式释放
/// 本地会话状态的操作，返回的旧列表必须把下线前的世界一起丢掉。
#[tokio::test]
async fn disconnect_invalidates_in_flight_collection() {
    let mock = Mock::new("direct");
    mock.script_sessions(vec![
        vec![],
        vec![session_json("acct-1", "192.0.2.2")],
        // 在途采集拿到的是"下线前"的列表。
        vec![session_json("acct-1", "192.0.2.2")],
        // disconnect_id 先查一次列表，确认目标还在。
        vec![session_json("acct-1", "192.0.2.2")],
        // 下线后的确认查询：目标已消失。
        vec![],
    ]);
    let settings = Settings {
        server: mock.base.clone(),
        traffic_enabled: true,
        // System 模式不会走 `clear()`，正是这条分支曾经漏掉代次递增。
        credential_store: CredentialStore::System,
        ..Default::default()
    };
    let mut c = Controller::new(settings);
    c.connect(
        Credential::new("test-user".into(), "secret".into()),
        "",
        true,
        |_| {},
    )
    .await
    .expect("mock 后台应接受后台登录");
    c.select("acct-1").expect("应能选中在线会话");

    let ticket = c.begin_collect().expect("需要后台客户端");
    let stale = Controller::collect(&ticket).await;
    assert!(matches!(&stale.rows, Ok(rows) if rows.len() == 1));
    let applied_before = c.applied_collect;

    // 结果还没提交，用户先点下线。
    c.disconnect("acct-1").await.expect("下线应成功");
    assert!(c.rows.is_empty(), "下线后本地不再持有该会话");
    // 把心跳拨到 31 秒前：如果旧结果刷新了心跳，停滞标记会被清掉。
    c.collect_clock
        .set(Some(Instant::now() - Duration::from_secs(31)));
    let bound_before = c.bound_network.clone();

    c.finish_session_collect(ticket, stale, |_| {}).await;

    assert!(c.rows.is_empty(), "旧采集结果不能把已下线的会话写回来");
    assert_eq!(c.missing, 0, "过期结果不能推进掉线计数");
    assert!(c.last_poll_failure.is_none(), "过期结果不能改写失败证据");
    assert!(c.latest_rates.is_empty(), "过期结果不能带回速率");
    assert_eq!(c.applied_collect, applied_before, "过期结果不占提交序号");
    assert_eq!(c.bound_network, bound_before, "过期结果不能改动网络绑定");
    assert!(c.snapshot().collector_stalled, "过期结果不能刷新心跳");
}

/// NewSession 重拨换了连接身份：重拨前领票的结果不能覆盖重拨后的状态。
#[tokio::test]
async fn new_session_redial_invalidates_in_flight_refresh() {
    let mock = Mock::new("direct");
    mock.script_sessions(vec![
        vec![],
        vec![session_json("acct-1", "192.0.2.2")],
        vec![session_json("acct-old", "192.0.2.2")],
        vec![],
        vec![session_json("acct-new", "192.0.2.2")],
    ]);
    // 三次解析刻意给出不同结果，让"谁被写回控制器"可观测：
    // 1. 建立连接时绑定 127.0.0.1；
    // 2. 旧采集解析不到网卡 → 用无源地址重建客户端（`bound_address()` 变 None）；
    // 3. 重拨时重新绑定 127.0.0.1。
    // 于是旧结果若被提交，控制器的客户端会退回"未绑定"那一份，而不只是界面数据变了。
    // 解析器必须在 connect 之前装好，否则首次连接会消耗掉计数器的第 0 次。
    let resolutions = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = resolutions.clone();
    let mut c = Controller::new(Settings {
        server: mock.base.clone(),
        ..Default::default()
    });
    c.resolve_network =
        Arc::new(
            move |_| match counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                1 => Ok(None),
                _ => Ok(Some(network::NetworkContext {
                    interface_name: "en0".into(),
                    ipv4: "127.0.0.1".into(),
                    mac: "02:00:00:00:00:01".into(),
                })),
            },
        );
    c.connect(
        Credential::new("test-user".into(), "secret".into()),
        "",
        true,
        |_| {},
    )
    .await
    .expect("mock 后台应接受后台登录");

    let ticket = c.begin_collect().expect("需要后台客户端");
    let stale = Controller::collect(&ticket).await;
    assert!(stale.rebound, "前置条件：旧结果确实重建过客户端");
    assert!(
        matches!(&stale.rows, Ok(rows) if rows.iter().any(|row| row.radacctid == "acct-old")),
        "前置条件：旧结果带的是重拨前的 rows"
    );
    let applied_before = c.applied_collect;

    c.reconnecting = true;
    c.connect(
        Credential::new("test-user".into(), "secret".into()),
        "",
        true,
        |_| {},
    )
    .await
    .expect("重拨应成功");
    c.reconnecting = false;
    assert_eq!(
        c.rows[0].radacctid, "acct-new",
        "前置条件：重拨后的会话列表"
    );
    let bound_after_redial = c.bound_network.clone();
    let client_address_after_redial = c.api.as_ref().expect("重拨后应有客户端").bound_address();
    assert_eq!(
        client_address_after_redial,
        Some(IpAddr::from([127, 0, 0, 1])),
        "前置条件：重拨后的客户端按新地址重建过"
    );

    c.finish_session_collect(ticket, stale, |_| {}).await;

    assert_eq!(
        c.rows[0].radacctid, "acct-new",
        "旧结果不能覆盖重拨后的会话"
    );
    assert_eq!(
        c.bound_network, bound_after_redial,
        "旧结果不能把重拨前的客户端绑定顶回来"
    );
    // 这个断言同时锁住 API 客户端与它携带的 cookie jar：旧采集的客户端克隆来自
    // 重拨前的 jar，若被写回，这里会看到 None（它被重建成无源地址）。
    assert_eq!(
        c.api.as_ref().expect("重拨后应有客户端").bound_address(),
        client_address_after_redial,
        "旧结果不能把旧客户端（及其 cookie jar）写回控制器"
    );
    assert_eq!(c.applied_collect, applied_before);
}

/// 重拨失败回滚恢复原连接，但**不会**让已作废的票据重新有效。
#[tokio::test]
async fn redial_rollback_does_not_revive_old_ticket() {
    let mock = Mock::new("direct");
    mock.script_sessions(vec![
        vec![],
        vec![session_json("acct-1", "192.0.2.2")],
        vec![session_json("acct-old", "192.0.2.2")],
    ]);
    let settings = Settings {
        server: mock.base.clone(),
        // 固定为 System：Memory 模式 `fail()` 会 `clear()`，那会掩盖
        // "回滚是否复活票据"这一层语义。
        credential_store: CredentialStore::System,
        ..Default::default()
    };
    let mut c = Controller::new(settings);
    c.connect(
        Credential::new("test-user".into(), "secret".into()),
        "",
        true,
        |_| {},
    )
    .await
    .expect("mock 后台应接受后台登录");

    let ticket = c.begin_collect().expect("需要后台客户端");
    let stale = Controller::collect(&ticket).await;
    let applied_before = c.applied_collect;
    let checkpoint = ReconnectCheckpoint::capture(&c);

    c.settings.server = "http://127.0.0.1:1/lfradius/".into();
    c.reconnecting = true;
    let failed = c
        .connect(
            Credential::new("test-user".into(), "secret".into()),
            "",
            true,
            |_| {},
        )
        .await;
    c.reconnecting = false;
    assert!(failed.is_err(), "后台连不上时重拨必须失败");

    checkpoint.restore(&mut c);
    assert_eq!(c.rows[0].radacctid, "acct-1", "回滚恢复重拨前的会话");

    c.finish_session_collect(ticket, stale, |_| {}).await;
    assert_eq!(c.rows[0].radacctid, "acct-1", "回滚不能让旧票据重新有效");
    assert_eq!(c.applied_collect, applied_before);
}

/// 两个并发手动刷新只发一次 HTTP；第二个立刻拿到当前快照。
#[tokio::test]
async fn manual_refresh_is_single_flight() {
    let mock = Mock::new("direct");
    mock.script_sessions(vec![vec![], vec![session_json("acct-1", "192.0.2.2")]]);
    let mut controller = Controller::new(Settings {
        server: mock.base.clone(),
        ..Default::default()
    });
    controller
        .connect(
            Credential::new("test-user".into(), "secret".into()),
            "",
            true,
            |_| {},
        )
        .await
        .expect("mock 后台应接受后台登录");
    // 第一次刷新在网卡解析上慢一拍，这段时间闸门是占着的。
    controller.resolve_network = Arc::new(|_| {
        std::thread::sleep(Duration::from_millis(800));
        Ok(None)
    });
    let state = Arc::new(crate::daemon::State::new(controller));
    let before = onlinelog_requests(&mock);

    let running_state = state.clone();
    let running = tokio::spawn(async move { running_state.refresh().await });
    tokio::time::sleep(Duration::from_millis(100)).await;

    let second = state.refresh().await.expect("并发刷新不该失败");
    let crate::daemon::RefreshOutcome::Busy(snapshot) = second else {
        panic!("已有刷新在跑时不该重新发起采集");
    };
    assert_eq!(snapshot.sessions.len(), 1, "挡住的那次照样回当前快照");
    assert_eq!(
        onlinelog_requests(&mock),
        before,
        "并发刷新没有发出第二次 HTTP"
    );

    let first = running
        .await
        .expect("刷新任务应结束")
        .expect("第一次刷新应成功");
    assert!(matches!(first, crate::daemon::RefreshOutcome::Applied(_)));
    assert_eq!(
        onlinelog_requests(&mock),
        before + 1,
        "只有第一次刷新发了请求"
    );

    // 闸门已释放：紧接着再刷一次，正常发出第二个请求。
    state.lock().await.resolve_network = Arc::new(|_| Ok(None));
    let third = state.refresh().await.expect("后续刷新应成功");
    assert!(matches!(third, crate::daemon::RefreshOutcome::Applied(_)));
    assert_eq!(onlinelog_requests(&mock), before + 2);
}

/// 请求失败后闸门必须释放：下一次刷新要能真的再发一次请求，而不是被挡住。
#[tokio::test]
async fn manual_refresh_gate_releases_after_failure() {
    let mock = Mock::new("direct");
    mock.script_sessions(vec![vec![], vec![session_json("acct-1", "192.0.2.2")]]);
    let mut controller = Controller::new(Settings {
        server: mock.base.clone(),
        ..Default::default()
    });
    controller
        .connect(
            Credential::new("test-user".into(), "secret".into()),
            "",
            true,
            |_| {},
        )
        .await
        .expect("mock 后台应接受后台登录");
    let state = Arc::new(crate::daemon::State::new(controller));
    // 停掉 mock，之后所有请求都会连接失败。
    drop(mock);

    let first = state.refresh().await;
    assert!(first.is_err(), "后台不可达时刷新应失败");
    let second = state.refresh().await;
    assert!(
        second.is_err(),
        "失败后闸门已释放，第二次能真的再发一次请求（而不是被挡住返回 Busy）"
    );
}

/// 任务被取消时闸门随 future 一起释放，不会永久占住。
#[tokio::test]
async fn manual_refresh_gate_releases_on_cancellation() {
    let mock = Mock::new("direct");
    mock.script_sessions(vec![vec![], vec![session_json("acct-1", "192.0.2.2")]]);
    let mut controller = Controller::new(Settings {
        server: mock.base.clone(),
        ..Default::default()
    });
    controller
        .connect(
            Credential::new("test-user".into(), "secret".into()),
            "",
            true,
            |_| {},
        )
        .await
        .expect("mock 后台应接受后台登录");
    controller.resolve_network = Arc::new(|_| {
        std::thread::sleep(Duration::from_millis(800));
        Ok(None)
    });
    let state = Arc::new(crate::daemon::State::new(controller));

    let running_state = state.clone();
    let running = tokio::spawn(async move { running_state.refresh().await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        matches!(
            state.refresh().await.expect("探测调用不该失败"),
            crate::daemon::RefreshOutcome::Busy(_)
        ),
        "前置条件：闸门确实被占着"
    );

    running.abort();
    let _ = running.await;

    state.lock().await.resolve_network = Arc::new(|_| Ok(None));
    let after = state.refresh().await.expect("取消之后应能再次刷新");
    assert!(matches!(after, crate::daemon::RefreshOutcome::Applied(_)));
}

/// 手动刷新的 single-flight 不影响定时采集：闸门被占着时 5 秒 worker 照常跑完。
#[tokio::test]
async fn timed_collection_is_not_blocked_by_manual_refresh() {
    let mock = Mock::new("direct");
    mock.script_sessions(vec![vec![], vec![session_json("acct-1", "192.0.2.2")]]);
    let mut controller = Controller::new(Settings {
        server: mock.base.clone(),
        ..Default::default()
    });
    controller
        .connect(
            Credential::new("test-user".into(), "secret".into()),
            "",
            true,
            |_| {},
        )
        .await
        .expect("mock 后台应接受后台登录");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = calls.clone();
    controller.resolve_network = Arc::new(move |_| {
        // 第一次（手动刷新）解析慢，之后（定时采集）立即返回。
        if counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            std::thread::sleep(Duration::from_millis(1_500));
        }
        Ok(None)
    });
    let state = Arc::new(crate::daemon::State::new(controller));

    let running_state = state.clone();
    let running = tokio::spawn(async move { running_state.refresh().await });
    tokio::time::sleep(Duration::from_millis(100)).await;

    tokio::time::timeout(Duration::from_millis(500), state.session_tick())
        .await
        .expect("定时采集不能被手动刷新闸门挡住");
    running.abort();
    let _ = running.await;
}

/// IPC 层的实际 Response：提交成功、被取代、被挡住、真正失败是四种不同文案。
#[test]
fn sessions_response_distinguishes_outcomes() {
    use crate::daemon::{RefreshOutcome, sessions_response};
    let mut c = Controller::default();
    let snapshot = c.snapshot();

    let applied = sessions_response(Ok(RefreshOutcome::Applied(snapshot.clone())));
    assert!(applied.ok);
    assert_eq!(applied.message, "会话刷新成功");
    assert!(applied.snapshot.is_some());

    let superseded = sessions_response(Ok(RefreshOutcome::Superseded(snapshot.clone())));
    assert!(superseded.ok, "结果被取代不是失败");
    assert_eq!(
        superseded.message,
        "会话刷新已被更新的操作取代，当前显示最新状态"
    );
    assert!(superseded.snapshot.is_some(), "被取代时仍有最新数据可看");

    let busy = sessions_response(Ok(RefreshOutcome::Busy(snapshot)));
    assert!(busy.ok, "已有刷新在跑也不是失败");
    assert_eq!(busy.message, "已有刷新正在进行，当前显示最新状态");
    assert!(busy.snapshot.is_some());

    let failed = sessions_response(Err(AppError::Rejected));
    assert!(!failed.ok, "只有真正报错才回 ok=false");
    assert!(failed.snapshot.is_none());
}

/// 端到端版：不构造 `RefreshOutcome`，而是让一次真实的手动刷新被定时采集抢先提交，
/// 再把 `State::refresh()` 的返回值交给 IPC 翻译层，断言最终 Response 的文案与数据。
#[tokio::test]
async fn superseded_refresh_reports_latest_state_over_ipc() {
    use crate::daemon::{State, sessions_response};
    let mock = Mock::new("direct");
    mock.script_sessions(vec![
        vec![],
        vec![session_json("acct-1", "192.0.2.2")],
        // 之后所有 onlinelog 都返回这一帧：先提交的定时采集写进快照。
        vec![session_json("acct-timed", "192.0.2.2")],
    ]);
    let mut controller = Controller::new(Settings {
        server: mock.base.clone(),
        ..Default::default()
    });
    controller
        .connect(
            Credential::new("test-user".into(), "secret".into()),
            "",
            true,
            |_| {},
        )
        .await
        .expect("mock 后台应接受后台登录");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = calls.clone();
    controller.resolve_network = Arc::new(move |_| {
        // 手动刷新在锁外慢一拍，给定时采集留出"后领票、先提交"的窗口。
        if counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            std::thread::sleep(Duration::from_millis(1_500));
        }
        Ok(None)
    });
    let state = Arc::new(State::new(controller));

    let manual_state = state.clone();
    let manual = tokio::spawn(async move { manual_state.refresh().await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    // 定时采集领到更大的票据序号，并且先返回、先提交。
    state.session_tick().await;
    let outcome = manual
        .await
        .expect("手动刷新任务应结束")
        .expect("被取代不是错误");

    let response = sessions_response(Ok(outcome));
    assert!(response.ok, "被更新的操作取代不是失败");
    assert_eq!(
        response.message, "会话刷新已被更新的操作取代，当前显示最新状态",
        "IPC 不能把作废结果说成刷新成功"
    );
    let snapshot = response.snapshot.expect("被取代时仍返回当前快照");
    assert!(
        snapshot
            .sessions
            .iter()
            .any(|row| row.radacctid == "acct-timed"),
        "返回的必须是定时采集刚提交的新状态：{:?}",
        snapshot.sessions
    );
}
