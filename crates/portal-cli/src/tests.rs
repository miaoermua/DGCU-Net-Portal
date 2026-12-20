use super::*;
use crate::network::NetworkContext;
use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

pub(crate) fn row(id: &str, time: u64, up: u64, down: u64) -> OnlineSession {
    OnlineSession {
        radacctid: id.into(),
        username: "test-user".into(),
        acctstarttime: "2026-01-01 00:00:00".into(),
        acctsessiontime: time,
        framedipaddress: Some("192.0.2.2".parse().unwrap()),
        acctinputoctets: up,
        acctoutputoctets: down,
    }
}
/// 与 `onlinelog` 返回结构一致的会话 JSON，供 `Mock::script_sessions` 使用。
/// `ip` 决定这条会话能否被 `unique_local_session` 按本机地址认领。
pub(crate) fn session_json(id: &str, ip: &str) -> serde_json::Value {
    serde_json::json!({
        "radacctid": id,
        "username": "test-user",
        "acctstarttime": "2026-01-01 00:00:00",
        "acctsessiontime": 60,
        "framedipaddress": ip,
        "acctinputoctets": 1024,
        "acctoutputoctets": 2048,
    })
}
/// 同上，但可以指定计费计数。速率用例需要让 `acctsessiontime` 与两个字节数
/// 真的前进，否则 `AccountingRates::update` 只会返回"等待计费更新"。
pub(crate) fn session_json_counters(
    id: &str,
    ip: &str,
    seconds: u64,
    up: u64,
    down: u64,
) -> serde_json::Value {
    serde_json::json!({
        "radacctid": id,
        "username": "test-user",
        "acctstarttime": "2026-01-01 00:00:00",
        "acctsessiontime": seconds,
        "framedipaddress": ip,
        "acctinputoctets": up,
        "acctoutputoctets": down,
    })
}
pub(crate) struct Mock {
    pub(crate) base: String,
    stop: Arc<AtomicBool>,
    pub(crate) requests: Arc<Mutex<Vec<String>>>,
    /// `onlinelog` 依次返回的会话集合，用完后一直返回最后一组。
    ///
    /// 认证流程会查两次会话：登录后台后取 baseline、Portal 认证后再取一次。
    /// 要复现「认证才产生新会话」，这两次必须给出不同结果，所以这里是个队列
    /// 而不是单个集合。留空时和真实环境「还没有任何在线会话」一致。
    sessions: Arc<Mutex<Vec<Vec<serde_json::Value>>>>,
    /// 打开后 `onlinelog` 一律返回失败信封：复现「登录成功但会话查询失败」。
    fail_sessions: Arc<AtomicBool>,
    /// `online` 模式下 `cmcc_login/` 先返回几次「用户已经在线」页。
    online_remaining: Arc<Mutex<usize>>,
    /// 让踢线请求返回 500，复现踢线失败。
    fail_kick: Arc<AtomicBool>,
    /// 把已在线页的表单 action 指向外部域名，验证凭据不会被发出。
    foreign_offline_action: Arc<AtomicBool>,
    /// 已在线页少一个隐藏字段，验证明确报错。
    missing_offline_field: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}
impl Drop for Mock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}
impl Mock {
    pub(crate) fn new(mode: &'static str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{addr}/lfradius/");
        let base2 = base.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let req2 = requests.clone();
        let sessions: Arc<Mutex<Vec<Vec<serde_json::Value>>>> = Arc::new(Mutex::new(Vec::new()));
        let sessions2 = sessions.clone();
        let fail_sessions = Arc::new(AtomicBool::new(false));
        let fail_sessions2 = fail_sessions.clone();
        let online_remaining = Arc::new(Mutex::new(0usize));
        let online_remaining2 = online_remaining.clone();
        let fail_kick = Arc::new(AtomicBool::new(false));
        let fail_kick2 = fail_kick.clone();
        let foreign_offline_action = Arc::new(AtomicBool::new(false));
        let foreign_offline_action2 = foreign_offline_action.clone();
        let missing_offline_field = Arc::new(AtomicBool::new(false));
        let missing_offline_field2 = missing_offline_field.clone();
        let handle = thread::spawn(move || {
            let mut onlinelog_calls = 0usize;
            while !stop2.load(Ordering::Relaxed) {
                let Ok((mut stream, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(2));
                    continue;
                };
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut data = Vec::new();
                let mut buf = [0; 4096];
                loop {
                    let n = stream.read(&mut buf).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    data.extend_from_slice(&buf[..n]);
                    if let Some(end) = data.windows(4).position(|x| x == b"\r\n\r\n") {
                        let header = String::from_utf8_lossy(&data[..end]);
                        let len = header
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length: ")
                                    .and_then(|v| v.parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if data.len() >= end + 4 + len {
                            break;
                        }
                    }
                }
                if data.is_empty() {
                    continue;
                }
                let request = String::from_utf8(data).unwrap();
                req2.lock().unwrap().push(request.clone());
                let path = request
                    .lines()
                    .next()
                    .unwrap()
                    .split_whitespace()
                    .nth(1)
                    .unwrap();
                let body = request.split("\r\n\r\n").nth(1).unwrap_or("");
                let mut status = 200;
                let mut extra = String::new();
                let reply = if mode.starts_with("discovery") && path == "/probe" {
                    let portal = format!(
                        "{base2}libs/portal/unify/portal.php/login/main/nasid/4/?clientmac=synthetic-secret&clientip=192.0.2.7"
                    );
                    match mode {
                        "discovery-http" => {
                            status = 302;
                            extra = format!("Location: {portal}\r\n");
                            String::new()
                        }
                        "discovery-js" => {
                            format!("<script>window.location.href='{portal}';</script>")
                        }
                        "discovery-meta" => {
                            format!("<meta http-equiv='refresh' content='0; URL={portal}'>")
                        }
                        "discovery-loop" => {
                            status = 302;
                            extra = "Location: /probe\r\n".into();
                            String::new()
                        }
                        "discovery-foreign" => {
                            status = 302;
                            extra="Location: http://untrusted.test/lfradius/libs/portal/unify/portal.php/login/main/nasid/4/\r\n".into();
                            String::new()
                        }
                        _ => "<html>Success</html>".into(),
                    }
                } else if path == "/backup" {
                    status = 302;
                    extra = format!(
                        "Location: {base2}libs/portal/unify/portal.php/login/main/nasid/4/\r\n"
                    );
                    String::new()
                } else if path.contains("main/nasid/") {
                    format!(
                        "<form method='post' action='{base2}libs/portal/unify/portal.php/login/cmcc_login/'><input name='usrname'><input name='passwd'><input name='nasid' value='4'><input name='usrmac' value='02:00:00:00:00:01'><input name='usrip' value='192.0.2.2'><input name='basip' value='192.0.2.10'><input name='portal_version' value='1'><input name='portal_papchap' value='pap'><input name='success' value='{base2}libs/portal/unify/portal.php/login/success/'><input name='fail' value='{base2}libs/portal/unify/portal.php/login/fail/'></form>"
                    )
                } else if path.ends_with("cmcc_login/") && body.starts_with("cmcc_login_value=") {
                    "<script>xhr.send(\"l=b3BhcXVl+/==\");</script>".into()
                } else if mode == "online" && path.ends_with("cmcc_login/") && {
                    let mut remaining = online_remaining2.lock().unwrap();
                    if *remaining > 0 {
                        *remaining -= 1;
                        true
                    } else {
                        false
                    }
                } {
                    let action = if foreign_offline_action2.load(Ordering::Relaxed) {
                        "http://untrusted.test/lfradius/libs/portal/unify/portal.php/login/portal_useroffline/".to_string()
                    } else {
                        format!("{base2}libs/portal/unify/portal.php/login/portal_useroffline/")
                    };
                    let usrip = if missing_offline_field2.load(Ordering::Relaxed) {
                        String::new()
                    } else {
                        "<input type='hidden' name='usrip' value='192.0.2.2'>".to_string()
                    };
                    format!(
                        "<div class='mbody'>用户已经在线，请先下线</div><form method='post' action='{action}'><input type='hidden' name='usrname' value='test-user'><input type='hidden' name='passwd' value='stored-hash'><input type='hidden' name='usrmac' value='02:00:00:00:00:01'>{usrip}<input type='hidden' name='unused' value='do-not-send'></form>"
                    )
                } else if mode == "online" && path.ends_with("portal_useroffline/") {
                    if fail_kick2.load(Ordering::Relaxed) {
                        status = 500;
                    }
                    "<div class='mbody'>已下线</div>".into()
                } else if path.ends_with("cmcc_login/") {
                    extra = "Set-Cookie: portal=synthetic; Path=/\r\n".into();
                    "<form method='post' action='/lfradius/libs/portal/unify/portal.php/login/cmcc_login/'><input value='opaque+/==' name='cmcc_login_value'></form>".into()
                } else if path.ends_with("cmcc_login_result/") {
                    "success".into()
                } else if path.ends_with("success/")
                    && mode != "direct"
                    && mode != "fake"
                    && mode != "online"
                {
                    status = 302;
                    extra = if mode == "evil" {
                        "Location: https://example.org/__coa_search_page/\r\n".into()
                    } else {
                        "Location: /lfradius/libs/portal/unify/portal.php/login/__coa_search_page/\r\n".into()
                    };
                    String::new()
                } else if path.ends_with("__coa_search_page/") {
                    extra = "Set-Cookie: dial=started; Path=/\r\n".into();
                    "<div>[代拨]</div><script>xhr.open('POST','__coa_search/')</script>".into()
                } else if path.ends_with("__coa_search/") {
                    if mode == "timeout" {
                        String::new()
                    } else {
                        "success".into()
                    }
                } else if path.contains("user_login") {
                    extra = "Set-Cookie: backend=synthetic; Path=/\r\n".into();
                    r#"{"v":{"success":1},"d":[]}"#.into()
                } else if path.contains("onlinelog") {
                    if request.contains("backend=synthetic")
                        && !fail_sessions2.load(Ordering::Relaxed)
                    {
                        let script = sessions2.lock().unwrap();
                        let rows = match script.as_slice() {
                            [] => Vec::new(),
                            queued => queued[onlinelog_calls.min(queued.len() - 1)].clone(),
                        };
                        drop(script);
                        onlinelog_calls += 1;
                        let total = rows.len();
                        format!(
                            r#"{{"v":{{"success":1}},"d":{{"data":{},"total":"{total}"}}}}"#,
                            serde_json::Value::Array(rows)
                        )
                    } else {
                        r#"{"v":{"success":0},"d":[]}"#.into()
                    }
                } else if path.contains("myinfo") {
                    if request.contains("backend=synthetic") {
                        r#"{"v":{"success":1},"d":{"myinfo":[{"name":"user","value":"202642710133"},{"name":"servername","value":"电信100M包年"},{"name":"expiretime","value":"2027-10-01 00:00:00"}]}}"#.into()
                    } else {
                        r#"{"v":{"success":0},"d":[]}"#.into()
                    }
                } else if path.contains("a=offline") {
                    // 下线接口的后台应答：成功信封。会话是否真的消失由
                    // `script_sessions` 的下一帧决定（真实后台是异步的）。
                    r#"{"v":{"success":1},"d":[]}"#.into()
                } else if mode == "fake" {
                    "<div>请登录</div>".into()
                } else {
                    "<div class='mbody'>登录成功</div>".into()
                };
                let response = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n{reply}",
                    reply.len()
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
        Self {
            base,
            stop,
            requests,
            sessions,
            fail_sessions,
            online_remaining,
            fail_kick,
            foreign_offline_action,
            missing_offline_field,
            handle: Some(handle),
        }
    }
    /// 安排 `onlinelog` 依次返回的会话快照。认证流程查两次，通常传
    /// `[认证前, 认证后]` 两组。传空（默认）表示始终没有在线会话。
    pub(crate) fn script_sessions(&self, snapshots: Vec<Vec<serde_json::Value>>) {
        *self.sessions.lock().unwrap() = snapshots;
    }
    /// 让 `onlinelog` 一律返回失败信封（不消费脚本帧）。
    pub(crate) fn fail_session_queries(&self) {
        self.fail_sessions.store(true, Ordering::Relaxed);
    }
    /// 恢复 `onlinelog` 的正常脚本行为。
    pub(crate) fn allow_session_queries(&self) {
        self.fail_sessions.store(false, Ordering::Relaxed);
    }
    /// 让接下来 `count` 次 `cmcc_login/` 返回「用户已经在线」页。
    pub(crate) fn return_online_pages(&self, count: usize) {
        *self.online_remaining.lock().unwrap() = count;
    }
    pub(crate) fn fail_kick(&self) {
        self.fail_kick.store(true, Ordering::Relaxed);
    }
    pub(crate) fn foreign_offline_action(&self) {
        self.foreign_offline_action.store(true, Ordering::Relaxed);
    }
    pub(crate) fn omit_offline_usrip(&self) {
        self.missing_offline_field.store(true, Ordering::Relaxed);
    }
    pub(crate) fn context(&self) -> CmccContext {
        CmccContext::from_portal_url(&format!(
            "{}libs/portal/unify/portal.php/login/main/nasid/4/?paip=192.0.2.99",
            self.base
        ))
        .unwrap()
    }
}
#[tokio::test]
async fn direct_and_hidden_basip_and_encoded_token() {
    let mock = Mock::new("direct");
    let client = PortalClient::new(&mock.base).unwrap();
    assert_eq!(
        client
            .cmcc_login(&mock.context(), "test-user", "secret-placeholder")
            .await
            .unwrap(),
        PortalLoginOutcome::Direct
    );
    let requests = mock.requests.lock().unwrap();
    let initial = requests.iter().find(|r| r.contains("usrname=")).unwrap();
    assert!(initial.contains("basip=192.0.2.10"));
    assert!(!initial.contains("basip=192.0.2.99"));
    let hidden = requests
        .iter()
        .find(|r| r.contains("cmcc_login_value="))
        .unwrap();
    assert!(hidden.contains("opaque%2B%2F%3D%3D"));
    assert!(hidden.contains("portal=synthetic"));
}

/// `online` 模式不注入已在线页时，认证路径与 `direct` 完全一致。
#[tokio::test]
async fn online_mode_without_online_page_keeps_normal_flow() {
    let mock = Mock::new("online");
    let client = PortalClient::new(&mock.base).unwrap();
    assert_eq!(
        client
            .cmcc_login(&mock.context(), "test-user", "secret-placeholder")
            .await
            .unwrap(),
        PortalLoginOutcome::Direct
    );
    let requests = mock.requests.lock().unwrap();
    assert!(!requests.iter().any(|r| r.contains("portal_useroffline/")));
    let hidden = requests
        .iter()
        .find(|r| r.contains("cmcc_login_value="))
        .unwrap();
    assert!(hidden.contains("opaque%2B%2F%3D%3D"));
}

/// 首次提交遇到「用户已经在线」→ 踢线 → 重新完整认证，最终成功。
#[tokio::test]
async fn already_online_is_kicked_then_reauthenticated() {
    let mock = Mock::new("online");
    mock.return_online_pages(1);
    let client = PortalClient::new(&mock.base).unwrap();
    let network = NetworkContext {
        interface_name: "en0".into(),
        ipv4: "192.0.2.77".into(),
        mac: "02:11:22:33:44:55".into(),
    };
    let context = CmccContext::with_network_context(&mock.context().portal_url, &network).unwrap();
    assert_eq!(
        client
            .cmcc_login(&context, "test-user", "secret-placeholder")
            .await
            .unwrap(),
        PortalLoginOutcome::Direct
    );
    let requests = mock.requests.lock().unwrap();
    let kicks: Vec<_> = requests
        .iter()
        .filter(|r| {
            r.starts_with("POST /lfradius/libs/portal/unify/portal.php/login/portal_useroffline/")
        })
        .collect();
    assert_eq!(kicks.len(), 1, "只应踢线一次");
    let kick = kicks[0];
    assert!(kick.contains("usrip=192.0.2.77"));
    assert!(kick.contains("usrmac=02%3A11%3A22%3A33%3A44%3A55"));
    // 其余隐藏字段（比如 unused / nasid / basip）不该跟着踢线请求发出。
    assert!(!kick.contains("unused="));
    assert!(!kick.contains("nasid="));
    assert!(!kick.contains("basip="));
    // 重新认证的完整流程仍然执行，并能取回隐藏载荷。
    assert!(requests.iter().any(|r| r.contains("cmcc_login_value=")));
    assert!(requests.last().unwrap().contains("success/"));
    assert!(
        !requests.iter().any(|r| r.contains("stored-hash")),
        "页面里的凭据原文不得被回传"
    );
}

#[tokio::test]
async fn kick_failure_has_its_own_error() {
    let mock = Mock::new("online");
    mock.return_online_pages(1);
    mock.fail_kick();
    let client = PortalClient::new(&mock.base).unwrap();
    let result = client
        .cmcc_login(&mock.context(), "test-user", "secret-placeholder")
        .await;
    assert!(
        matches!(result, Err(AppError::InvalidResponse("账号已在线踢线失败"))),
        "unexpected result: {result:?}"
    );
}

#[tokio::test]
async fn foreign_offline_action_is_rejected_without_sending_credentials() {
    let mock = Mock::new("online");
    mock.return_online_pages(1);
    mock.foreign_offline_action();
    let client = PortalClient::new(&mock.base).unwrap();
    let secret = "secret-placeholder";
    let result = client
        .cmcc_login(&mock.context(), "test-user", secret)
        .await;
    assert!(
        matches!(result, Err(AppError::Redirect)),
        "unexpected result: {result:?}"
    );
    let requests = mock.requests.lock().unwrap();
    // 外部 action 既不能被访问，也不能收到任何踢线请求。最初的认证提交仍会
    // 包含凭据，但只发往本机可信 Portal 的 cmcc_login/，不能因此判失败。
    assert!(!requests.iter().any(|r| r.contains("untrusted.test")));
    assert!(!requests.iter().any(|r| r.contains("portal_useroffline/")));
    assert!(
        requests
            .iter()
            .any(|r| r.contains("cmcc_login/") && r.contains(secret))
    );
}

#[tokio::test]
async fn incomplete_offline_form_is_rejected() {
    let mock = Mock::new("online");
    mock.return_online_pages(1);
    mock.omit_offline_usrip();
    let client = PortalClient::new(&mock.base).unwrap();
    let result = client
        .cmcc_login(&mock.context(), "test-user", "secret-placeholder")
        .await;
    assert!(
        matches!(
            result,
            Err(AppError::InvalidResponse("账号已在线表单缺少必要字段"))
        ),
        "unexpected result: {result:?}"
    );
    let requests = mock.requests.lock().unwrap();
    assert!(!requests.iter().any(|r| r.contains("portal_useroffline/")));
}

#[tokio::test]
async fn repeated_online_pages_exhaust_retries() {
    let mock = Mock::new("online");
    mock.return_online_pages(3);
    let client = PortalClient::new(&mock.base).unwrap();
    let result = client
        .cmcc_login(&mock.context(), "test-user", "secret-placeholder")
        .await;
    assert!(
        matches!(result, Err(AppError::InvalidResponse("账号已在线重试耗尽"))),
        "unexpected result: {result:?}"
    );
    let kicks = mock
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.contains("portal_useroffline/"))
        .count();
    assert_eq!(kicks, 2, "最多两轮踢线重试");
}

#[tokio::test]
async fn dial_follows_wait_page_and_retains_cookies() {
    let mock = Mock::new("dial");
    let client = PortalClient::new(&mock.base).unwrap();
    assert_eq!(
        client
            .cmcc_login(&mock.context(), "test-user", "secret-placeholder")
            .await
            .unwrap(),
        PortalLoginOutcome::Dialed
    );
    let requests = mock.requests.lock().unwrap();
    let poll = requests
        .iter()
        .find(|r| r.starts_with("POST /lfradius/libs/portal/unify/portal.php/login/__coa_search/"))
        .unwrap();
    assert!(poll.contains("dial=started"));
    assert!(poll.ends_with("\r\n\r\n"));
    assert!(requests.last().unwrap().contains("success/success/1"));
}
#[tokio::test]
async fn untrusted_redirect_is_rejected() {
    let mock = Mock::new("evil");
    let client = PortalClient::new(&mock.base).unwrap();
    assert!(matches!(
        client
            .cmcc_login(&mock.context(), "test-user", "test-password")
            .await,
        Err(AppError::Redirect)
    ));
}
#[tokio::test]
async fn http_200_does_not_imply_auth_success() {
    let mock = Mock::new("fake");
    let client = PortalClient::new(&mock.base).unwrap();
    assert!(matches!(
        client
            .cmcc_login(&mock.context(), "test-user", "test-password")
            .await,
        Err(AppError::InvalidResponse(_))
    ));
}
#[tokio::test]
async fn dial_wait_has_deadline() {
    let mock = Mock::new("timeout");
    let client = PortalClient::new(&mock.base).unwrap();
    let result = client
        .cmcc_login(&mock.context(), "test-user", "test-password")
        .await;
    assert!(
        matches!(result, Err(AppError::Timeout("代拨"))),
        "unexpected result: {result:?}"
    );
}
#[tokio::test]
async fn backend_cookie_survives_across_commands() {
    let mock = Mock::new("direct");
    let logs = crate::logging::LogBuffer::default();
    logs.set_enabled(true);
    let client = PortalClient::new(&mock.base)
        .unwrap()
        .with_logs(logs.clone());
    assert!(client.sessions().await.is_err());
    client.login("test-user", "test-password").await.unwrap();
    assert!(client.clone().sessions().await.unwrap().is_empty());
    assert!(
        logs.entries()
            .iter()
            .any(|entry| entry.code == "backend.accepted")
    );
    let text = serde_json::to_string(&logs.entries()).unwrap();
    assert!(!text.contains("test-password"));
    assert!(!text.contains("test-user"));
    assert!(!text.contains("synthetic"));
}
#[tokio::test]
async fn rebind_keeps_the_backend_cookie() {
    let mock = Mock::new("direct");
    let mut client = PortalClient::new(&mock.base).unwrap();
    client.login("test-user", "test-password").await.unwrap();
    assert!(client.sessions().await.is_ok());
    // 换一个源地址重建客户端，等价于"网卡地址变了之后重新绑定"。
    let loopback = Some(std::net::IpAddr::from([127, 0, 0, 1]));
    client.rebind(loopback).unwrap();
    assert_eq!(client.bound_address(), loopback);
    // 重建后的 client 必须还带着 backend Cookie：没有它 onlinelog 会拒绝。
    assert!(client.sessions().await.is_ok());
}
#[test]
fn base_url_is_normalized_for_relative_joins() {
    assert!(
        normalize_base("http://172.18.100.65/lfradius")
            .unwrap()
            .as_str()
            .ends_with("/lfradius/")
    );
    assert!(matches!(
        normalize_base("http://172.18.100.65/lfradius/?c=user"),
        Err(AppError::InvalidUrl)
    ));
    assert!(matches!(
        normalize_base("ftp://172.18.100.65/lfradius/"),
        Err(AppError::InvalidUrl)
    ));
}
#[test]
fn counters_use_accounting_seconds_not_poll_seconds() {
    let mut rates = traffic::AccountingRates::default();
    assert!(
        rates.update(&[row("1", 60, 100, 1000)])["1"]
            .download_bps
            .is_none()
    );
    assert!(
        rates.update(&[row("1", 60, 100, 1000)])["1"]
            .download_bps
            .is_none()
    );
    assert_eq!(
        rates.update(&[row("1", 120, 700, 7000)])["1"].download_bps,
        Some(100.0)
    );
    assert!(
        rates.update(&[row("1", 120, 700, 7000)])["1"]
            .download_bps
            .is_none()
    );
    assert!(
        rates.update(&[row("2", 30, 80000, 80000)])["2"]
            .download_bps
            .is_none()
    );
}
#[test]
fn parse_har_numbers_and_missing_ip() {
    let row:OnlineSession=serde_json::from_value(serde_json::json!({"radacctid":"s","username":"u","acctstarttime":"t","acctsessiontime":"60","framedipaddress":"","acctinputoctets":"7","acctoutputoctets":12})).unwrap();
    assert_eq!(row.acctsessiontime, 60);
    assert_eq!(row.framedipaddress, None);
}
#[test]
fn bandwidth_tier_covers_known_and_future_plans() {
    assert_eq!(bandwidth_tier("电信100M包年").as_deref(), Some("100Mbps"));
    assert_eq!(bandwidth_tier("电信20M包月").as_deref(), Some("20Mbps"));
    assert_eq!(bandwidth_tier("电信300M包年").as_deref(), Some("300Mbps"));
    // 后台日后新增档位时无需改代码。
    assert_eq!(bandwidth_tier("电信500M包年").as_deref(), Some("500Mbps"));
    assert_eq!(bandwidth_tier("电信1000M包年").as_deref(), Some("1000Mbps"));
    assert_eq!(bandwidth_tier("电信100兆包年").as_deref(), Some("100Mbps"));
    // 只有紧跟 M 的数字才算档位，年限不会被误读。
    assert_eq!(bandwidth_tier("2年100M包年").as_deref(), Some("100Mbps"));
    // 认不出的写法返回 None，由界面回退到原始套餐名。
    assert_eq!(bandwidth_tier("电信千兆包年"), None);
    assert_eq!(bandwidth_tier(""), None);
}
#[test]
fn student_plan_is_the_unpurchased_one() {
    // 后台给未订购账号的套餐名就是“学生”，本来也认不出带宽档位。
    assert!(unpurchased_plan("学生", None));
    assert!(unpurchased_plan("学生套餐", None));
    // 能认出带宽的一律按已订购处理，包括日后可能出现的带档位写法。
    assert!(!unpurchased_plan(
        "电信100M包年",
        bandwidth_tier("电信100M包年").as_deref()
    ));
    assert!(!unpurchased_plan(
        "学生100M包年",
        bandwidth_tier("学生100M包年").as_deref()
    ));
    // 只是认不出写法的套餐名照旧显示原样，不能被当成未订购。
    assert!(!unpurchased_plan(
        "电信千兆包年",
        bandwidth_tier("电信千兆包年").as_deref()
    ));
    assert!(!unpurchased_plan("", None));
}
#[test]
fn expires_on_keeps_the_date_only() {
    assert_eq!(
        expires_on("2027-10-01 00:00:00").as_deref(),
        Some("2027-10-01")
    );
    assert_eq!(
        expires_on("2027-10-01T00:00:00").as_deref(),
        Some("2027-10-01")
    );
    assert_eq!(expires_on(""), None);
}
#[tokio::test]
async fn account_info_needs_the_backend_cookie() {
    let mock = Mock::new("direct");
    let client = PortalClient::new(&mock.base).unwrap();
    // 未登录后台时读不到，但这是个可忽略的普通错误。
    assert!(client.account().await.is_err());
    client
        .login("test-user", "secret-placeholder")
        .await
        .unwrap();
    let account = client.account().await.unwrap();
    assert_eq!(account.plan, "电信100M包年");
    assert_eq!(account.bandwidth.as_deref(), Some("100Mbps"));
    assert_eq!(account.expires_on.as_deref(), Some("2027-10-01"));
    assert!(!account.unpurchased);
}
#[test]
fn refuses_ambiguous_or_old_session() {
    assert!(new_session_id(&[row("old", 1, 0, 0)], &[row("old", 1, 0, 0)]).is_none());
    assert!(new_session_id(&[], &[row("a", 1, 0, 0), row("b", 1, 0, 0)]).is_none());
}
/// 仅内存模式只影响密码存哪里：重连与后台服务是独立选项，保存时必须原样保留。
#[test]
fn memory_settings_keep_redial_and_background_service_choices() {
    let mut s = settings::Settings {
        username: "test-user".into(),
        reconnect_mode: settings::ReconnectMode::TerminateAndReconnect,
        service_enabled: true,
        credential_store: settings::CredentialStore::Memory,
        ..Default::default()
    };
    s.normalize().unwrap();
    assert!(s.username.is_empty(), "用户名仍按既有设计不落盘");
    assert_eq!(s.credential_store, settings::CredentialStore::Memory);
    assert_eq!(
        s.reconnect_mode,
        settings::ReconnectMode::TerminateAndReconnect
    );
    assert!(s.service_enabled);
}

/// 序列化后的设置里不能出现密码字段或密码内容：仅内存模式的承诺就是这个。
#[test]
fn memory_settings_never_serialize_a_password() {
    let mut s = settings::Settings {
        username: "test-user".into(),
        credential_store: settings::CredentialStore::Memory,
        reconnect_mode: settings::ReconnectMode::NewSession,
        ..Default::default()
    };
    s.normalize().unwrap();
    let json = serde_json::to_string(&s).unwrap();
    assert!(!json.contains("password"), "{json}");
    assert!(!json.contains("test-user"), "{json}");
}
#[test]
fn unicode_redaction_does_not_panic() {
    assert_eq!(redact("测试用户名六"), "测试***名六");
}

/// 账号名要脱敏后才会进日志和界面：短名全掩，长名留头尾两字符。
#[test]
fn redaction_keeps_only_the_edges() {
    assert_eq!(redact("ab"), "****");
    assert_eq!(redact("abcd"), "****");
    assert_eq!(redact("abcde"), "ab***de");
    // 空串与单字符都不该 panic。
    assert_eq!(redact(""), "****");
}

/// 反代或错误配置常把凭据塞进地址里：这类 URL 必须被拒绝，而不是带密码去请求。
#[test]
fn urls_carrying_credentials_are_rejected() {
    for value in [
        "http://user:pass@172.18.100.65/lfradius/",
        "http://user@172.18.100.65/lfradius/",
        "ftp://172.18.100.65/",
        "not a url",
        "",
    ] {
        assert!(
            matches!(validate_url(value), Err(AppError::InvalidUrl)),
            "{value}"
        );
    }
    assert!(validate_url("http://172.18.100.65/lfradius/").is_ok());
    assert!(validate_url("https://example.test/").is_ok());
}

/// 后台地址里的查询串与片段会被 `Url::join` 悄悄丢掉，参数错时很难察觉，直接拒绝。
#[test]
fn base_url_rejects_query_and_fragment() {
    assert!(matches!(
        normalize_base("http://172.18.100.65/lfradius/#frag"),
        Err(AppError::InvalidUrl)
    ));
    assert!(normalize_base("https://example.test/lfradius").is_ok());
}

/// `new_session_id` 只在「恰好新增一条」时返回它：零条说明没登录上，
/// 多条说明分不清是哪台设备，必须交给用户选。
#[test]
fn only_a_single_new_session_is_adopted() {
    assert_eq!(
        new_session_id(
            &[row("old", 1, 0, 0)],
            &[row("old", 1, 0, 0), row("new", 1, 0, 0)]
        ),
        Some("new".into())
    );
    assert_eq!(new_session_id(&[], &[]), None);
    assert_eq!(
        new_session_id(
            &[],
            &[row("a", 1, 0, 0), row("b", 1, 0, 0), row("c", 1, 0, 0)]
        ),
        None
    );
}

/// 双开回归测试：端点上有活着的同版本实例时，第二个 daemon 必须让位。
/// 以前用 try_overwrite(true) 会删掉对方的端点文件重新绑定，两个进程都活着，
/// 但先启动的那个再也收不到请求，也不会退出。
#[cfg(unix)]
#[tokio::test]
async fn second_daemon_yields_to_live_endpoint() {
    let socket = test_socket_name("yield");
    let live = fake_daemon(&socket, env!("CARGO_PKG_VERSION")).await;
    assert!(daemon::bind_endpoint(&socket).await.unwrap().is_none());
    // 让位的一方不能动别人的端点文件：假实例仍然收得到连接。
    assert!(ipc::request_on(&socket, ipc::Request::Status).await.is_ok());
    live.abort();
    let _ = std::fs::remove_file(format!("/tmp/{socket}"));
}
/// 升级路径：端点上是旧版本 daemon 时应当接管，否则界面会一直连在旧进程上。
#[cfg(unix)]
#[tokio::test]
async fn outdated_daemon_is_replaced() {
    let socket = test_socket_name("outdated");
    let old = fake_daemon(&socket, "0.0.1").await;
    assert!(daemon::bind_endpoint(&socket).await.unwrap().is_some());
    old.abort();
    let _ = std::fs::remove_file(format!("/tmp/{socket}"));
}
/// daemon 退出走的是 std::process::exit，端点文件会留在原地；重启必须能捡回它。
#[cfg(unix)]
#[tokio::test]
async fn stale_endpoint_file_is_reclaimed() {
    let socket = test_socket_name("stale");
    let path = format!("/tmp/{socket}");
    // 只绑上再关掉，留下一个没人监听的端点文件。
    drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
    assert!(daemon::bind_endpoint(&socket).await.unwrap().is_some());
    let _ = std::fs::remove_file(path);
}
/// 启动一个用临时端点、临时控制器的真 daemon。
#[cfg(unix)]
async fn serve_temp_daemon(
    tag: &str,
    state: Arc<daemon::State>,
) -> (
    String,
    tokio::task::JoinHandle<Result<(), Box<dyn std::error::Error + Send + Sync>>>,
) {
    let socket = test_socket_name(tag);
    let listener = daemon::bind_endpoint(&socket)
        .await
        .expect("绑定测试端点")
        .expect("测试端点不应被其他 daemon 占用");
    let server = tokio::spawn(daemon::serve_on(
        listener,
        state,
        logging::LogBuffer::default(),
    ));
    (socket, server)
}
/// T1：`Status` 读已发布快照，不等待控制器锁。
///
/// 持锁任务在锁内 `forget()` 之后刻意不释放锁：此时控制器已经是新状态，但没有
/// 发布，所以 `Status` 必须仍返回旧快照且立刻返回。释放锁之后才能读到新快照。
#[cfg(unix)]
#[tokio::test]
async fn status_reads_published_snapshot_without_waiting_for_lock() {
    let state = Arc::new(daemon::State::new(controller::Controller::with_logs(
        settings::Settings::default(),
        logging::LogBuffer::default(),
    )));
    let (socket, server) = serve_temp_daemon("snapshot-status", state.clone()).await;

    let initial = ipc::request_on(&socket, ipc::Request::Status)
        .await
        .expect("Status 应成功")
        .snapshot
        .expect("Status 必须带快照");

    let (locked_tx, locked_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let holder = state.clone();
    let holder_task = tokio::spawn(async move {
        let mut controller = holder.lock().await;
        controller.forget();
        locked_tx.send(()).unwrap();
        let _ = release_rx.await;
        drop(controller);
    });
    locked_rx.await.unwrap();

    let held = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        ipc::request_on(&socket, ipc::Request::Status),
    )
    .await
    .expect("Status 不应等待控制器锁")
    .expect("Status 应成功")
    .snapshot
    .expect("Status 必须带快照");
    assert_eq!(
        held.message, initial.message,
        "锁未释放前不能看到锁内的修改"
    );

    let _ = release_tx.send(());
    holder_task.await.unwrap();
    let released = ipc::request_on(&socket, ipc::Request::Status)
        .await
        .expect("Status 应成功")
        .snapshot
        .expect("Status 必须带快照");
    assert_eq!(released.message, "已清除本地会话；这不代表远端已经下线");

    server.abort();
    tokio::task::yield_now().await;
    let _ = std::fs::remove_file(format!("/tmp/{socket}"));
}
/// T2：IPC 改状态后，快照随之更新，且响应里的快照与已发布快照来自同一次持锁区间。
#[cfg(unix)]
#[tokio::test]
async fn ipc_mutations_publish_snapshot() {
    let mock = Mock::new("direct");
    mock.script_sessions(vec![vec![], vec![session_json("acct-1", "192.0.2.2")]]);
    let settings = settings::Settings {
        server: mock.base.clone(),
        ..Default::default()
    };
    let state = Arc::new(daemon::State::new(controller::Controller::with_logs(
        settings,
        logging::LogBuffer::default(),
    )));
    {
        let mut controller = state.lock().await;
        controller
            .connect(
                Credential::new("test-user".into(), "secret".into()),
                "",
                true,
                |_| {},
            )
            .await
            .expect("mock 后台应接受后台登录");
    }
    assert_eq!(state.snapshot().sessions.len(), 1);
    assert_eq!(state.snapshot().selected_id, None);

    let (socket, server) = serve_temp_daemon("snapshot-ipc", state.clone()).await;

    let selected = ipc::request_on(
        &socket,
        ipc::Request::Select {
            session_id: "acct-1".into(),
        },
    )
    .await
    .expect("Select 应成功");
    assert!(selected.ok);
    let after_select = ipc::request_on(&socket, ipc::Request::Status)
        .await
        .expect("Status 应成功")
        .snapshot
        .expect("Status 必须带快照");
    assert_eq!(after_select.selected_id.as_deref(), Some("acct-1"));
    assert_eq!(after_select.message, "已切换管理会话");
    assert_eq!(
        selected.snapshot.as_ref().map(|s| s.selected_id.clone()),
        Some(after_select.selected_id.clone())
    );

    let forgot = ipc::request_on(&socket, ipc::Request::Forget)
        .await
        .expect("Forget 应成功");
    assert!(forgot.ok);
    let after_forget = ipc::request_on(&socket, ipc::Request::Status)
        .await
        .expect("Status 应成功")
        .snapshot
        .expect("Status 必须带快照");
    assert_eq!(after_forget.selected_id, None);
    assert!(after_forget.sessions.is_empty());
    assert_eq!(after_forget.status, "idle");
    assert_eq!(after_forget.message, "已清除本地会话；这不代表远端已经下线");
    assert_eq!(
        forgot.snapshot.expect("Forget 应带快照").message,
        after_forget.message
    );

    server.abort();
    tokio::task::yield_now().await;
    let _ = std::fs::remove_file(format!("/tmp/{socket}"));
}
/// T3：后台任务（与采集 worker 相同的取锁 → `redial_tick()` → 释放）改变状态后
/// 快照同步更新。改造后 5 秒 worker 是唯一的周期采集者，这里跟着它走。
#[tokio::test]
async fn background_tick_publishes_snapshot() {
    let mock = Mock::new("direct");
    mock.script_sessions(vec![
        vec![],
        vec![session_json("acct-1", "192.0.2.2")],
        vec![
            session_json("acct-1", "192.0.2.2"),
            session_json("acct-2", "192.0.2.3"),
        ],
    ]);
    let settings = settings::Settings {
        server: mock.base.clone(),
        ..Default::default()
    };
    let state = Arc::new(daemon::State::new(controller::Controller::with_logs(
        settings,
        logging::LogBuffer::default(),
    )));
    {
        let mut controller = state.lock().await;
        controller
            .connect(
                Credential::new("test-user".into(), "secret".into()),
                "",
                true,
                |_| {},
            )
            .await
            .expect("mock 后台应接受后台登录");
    }
    assert_eq!(state.snapshot().sessions.len(), 1);

    let worker = state.clone();
    tokio::spawn(async move {
        worker.lock().await.redial_tick(|_| {}).await;
    })
    .await
    .unwrap();

    let snapshot = state.snapshot();
    assert_eq!(snapshot.sessions.len(), 2, "tick 的新会话没有发布出去");
    assert!(snapshot.authenticated);
    assert_eq!(snapshot.status, "backend");
}
/// T4：请求返回错误、但失败前已经改过状态时，快照仍要发布失败后的状态。
#[cfg(unix)]
#[tokio::test]
async fn failed_up_publishes_error_snapshot() {
    let settings = settings::Settings {
        // 端口 1 上没有监听者，连接会被立刻拒绝，不需要等超时。
        server: "http://127.0.0.1:1/".into(),
        ..Default::default()
    };
    let state = Arc::new(daemon::State::new(controller::Controller::with_logs(
        settings,
        logging::LogBuffer::default(),
    )));
    let (socket, server) = serve_temp_daemon("snapshot-failed-up", state.clone()).await;

    let failed = ipc::request_on(
        &socket,
        ipc::Request::Up {
            username: "test-user".into(),
            password: "secret".into(),
            portal_url: String::new(),
            backend_only: true,
        },
    )
    .await
    .expect("Up 应返回响应");
    assert!(!failed.ok);

    let snapshot = ipc::request_on(&socket, ipc::Request::Status)
        .await
        .expect("Status 应成功")
        .snapshot
        .expect("Status 必须带快照");
    assert_eq!(snapshot.status, "error");
    assert!(!snapshot.authenticated);
    assert_eq!(snapshot.message, failed.message);
    assert!(snapshot.message.starts_with("请求失败"));

    server.abort();
    tokio::task::yield_now().await;
    let _ = std::fs::remove_file(format!("/tmp/{socket}"));
}
/// T5：并发读取只能看到某一次操作的完整投影，不会读到两次操作各写一半的状态。
#[tokio::test]
async fn published_snapshot_is_never_mixed() {
    let settings = settings::Settings {
        server: "http://127.0.0.1:1/".into(),
        ..Default::default()
    };
    let state = Arc::new(daemon::State::new(controller::Controller::with_logs(
        settings,
        logging::LogBuffer::default(),
    )));
    let initial_message = state.snapshot().message;
    let forgot_message = "已清除本地会话；这不代表远端已经下线";
    let writing = Arc::new(AtomicBool::new(true));
    let writer = {
        let state = state.clone();
        let writing = writing.clone();
        tokio::spawn(async move {
            for _ in 0..6 {
                state.lock().await.forget();
                tokio::task::yield_now().await;
                let mut controller = state.lock().await;
                let _ = controller
                    .connect(
                        Credential::new("test-user".into(), "secret".into()),
                        "",
                        true,
                        |_| {},
                    )
                    .await;
                drop(controller);
                tokio::task::yield_now().await;
            }
            writing.store(false, Ordering::Relaxed);
        })
    };

    let mut samples = 0usize;
    while writing.load(Ordering::Relaxed) {
        let snapshot = state.snapshot();
        let complete = (snapshot.status == "idle"
            && (snapshot.message == initial_message || snapshot.message == forgot_message))
            || (snapshot.status == "error" && snapshot.message.starts_with("请求失败"));
        assert!(complete, "快照混合了不同操作的字段: {snapshot:?}");
        samples += 1;
        tokio::task::yield_now().await;
    }
    writer.await.unwrap();
    assert!(samples > 0);
}
/// 只回一条 Status 的最小 daemon，用来验证抢占保护。刻意不复用 `daemon::serve`，
/// 免得测试读真实设置、真的发起登录。
#[cfg(unix)]
async fn fake_daemon(socket_name: &str, version: &str) -> tokio::task::JoinHandle<()> {
    let path = format!("/tmp/{socket_name}");
    let _ = std::fs::remove_file(&path);
    let listener = tokio::net::UnixListener::bind(path).unwrap();
    let response = serde_json::to_string(&ipc::Response {
        ok: true,
        message: "daemon 正在运行".into(),
        version: Some(version.into()),
        ..Default::default()
    })
    .unwrap();
    tokio::spawn(async move {
        use tokio::io::AsyncWriteExt as _;
        while let Ok((mut stream, _)) = listener.accept().await {
            let _ = stream.write_all(response.as_bytes()).await;
            let _ = stream.write_all(b"\n").await;
        }
    })
}
/// 每个测试用独立端点名，避免并发测试看到对方的文件。
#[cfg(unix)]
fn test_socket_name(tag: &str) -> String {
    format!("portal-cli-test-{}-{tag}", std::process::id())
}
