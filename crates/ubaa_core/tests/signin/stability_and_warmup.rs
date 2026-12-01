use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use ubaa_core::facade::testing::{
    FileSessionStore, HttpRequest, HttpResponse, HttpTransport, SessionSnapshot, SessionStore,
    from_webvpn_url,
};
use ubaa_core::facade::{
    ConnectionMode, ErrorCode, ErrorKind, Result, RouteClient, UbaaError,
};

const USER_ID: &str = "user-safe";
const SCHEDULE_ID: &str = "schedule-safe";
const SESSION_ID: &str = "session-safe";

#[derive(Clone)]
enum SubmitOutcome {
    Response(u16, String),
    Timeout,
}

#[derive(Clone)]
struct ScriptedSignin {
    state: Arc<Mutex<ScriptState>>,
}

struct ScriptState {
    date_header: Option<String>,
    today: VecDeque<String>,
    submits: VecDeque<SubmitOutcome>,
    login_calls: usize,
    write_calls: usize,
}

impl ScriptedSignin {
    fn new(
        today: impl IntoIterator<Item = String>,
        submits: impl IntoIterator<Item = SubmitOutcome>,
    ) -> Self {
        Self {
            state: Arc::new(Mutex::new(ScriptState {
                date_header: None,
                today: today.into_iter().collect(),
                submits: submits.into_iter().collect(),
                login_calls: 0,
                write_calls: 0,
            })),
        }
    }

    fn with_date_header(self, value: &str) -> Self {
        self.state.lock().expect("lock").date_header = Some(value.to_owned());
        self
    }

    fn login_calls(&self) -> usize {
        self.state.lock().expect("lock").login_calls
    }

    fn write_calls(&self) -> usize {
        self.state.lock().expect("lock").write_calls
    }
}

#[async_trait]
impl HttpTransport for ScriptedSignin {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse> {
        let direct_url = from_webvpn_url(&request.url).unwrap_or_else(|_| request.url.clone());
        let parsed = url::Url::parse(&direct_url).expect("测试 URL 有效");
        let mut state = self.state.lock().expect("lock");
        let attach_date = |mut resp: HttpResponse, date: &Option<String>| {
            if let Some(value) = date {
                resp.headers.insert("Date".to_owned(), vec![value.clone()]);
            }
            resp
        };
        match parsed.path() {
            "/" => Ok(attach_date(
                HttpResponse::new(
                    200,
                    "https://iclass.buaa.edu.cn:8346/?loginName=login-safe",
                    Vec::new(),
                ),
                &state.date_header,
            )),
            "/app/user/login.action" => {
                state.login_calls += 1;
                Ok(attach_date(
                    HttpResponse::new(
                        200,
                        request.url,
                        format!(
                            r#"{{"STATUS":"0","result":{{"id":"{USER_ID}","sessionId":"{SESSION_ID}"}}}}"#
                        )
                        .into_bytes(),
                    ),
                    &state.date_header,
                ))
            }
            "/app/course/get_stu_course_sched.action" => {
                let body = state.today.pop_front().ok_or_else(|| {
                    UbaaError::new(ErrorCode::InternalError, ErrorKind::Internal, false, "缺少今日课程")
                })?;
                Ok(attach_date(
                    HttpResponse::new(200, request.url, body.into_bytes()),
                    &state.date_header,
                ))
            }
            "/app/course/stu_auto_sign.action" => {
                state.write_calls += 1;
                match state.submits.pop_front().expect("缺少提交响应") {
                    SubmitOutcome::Response(status, body) => Ok(attach_date(
                        HttpResponse::new(status, request.url, body.into_bytes()),
                        &state.date_header,
                    )),
                    SubmitOutcome::Timeout => {
                        Err(UbaaError::new(
                            ErrorCode::Timeout,
                            ErrorKind::Network,
                            true,
                            "服务响应较慢",
                        ))
                    }
                }
            }
            _ => unreachable!("未预期的测试路径"),
        }
    }
}

fn today_json(status: i32) -> String {
    format!(
        r#"{{"STATUS":"0","result":[{{"id":"{SCHEDULE_ID}","courseName":"脱敏课程","classBeginTime":"08:00","classEndTime":"09:40","signStatus":{status}}}]}}"#
    )
}

fn build_client(name: &str, transport: ScriptedSignin) -> (RouteClient, std::path::PathBuf) {
    let root = std::env::temp_dir().join(format!(
        "ubaa-signin-stability-{name}-{}-{:?}",
        std::process::id(),
        std::thread::current().id(),
    ));
    let _ = std::fs::remove_dir_all(&root);
    let store = FileSessionStore::new(&root).expect("创建会话存储");
    store
        .save(&SessionSnapshot {
            mode: ConnectionMode::Direct,
            cookies: Vec::new(),
            authenticated_at: 1_000,
            last_activity: 1_001,
        })
        .expect("写入会话");
    let client =
        RouteClient::with_transport(ConnectionMode::Direct, transport, store).expect("创建客户端");
    (client, root)
}

#[tokio::test(start_paused = true)]
async fn 会话预热强制刷新_iclass_会话并校准服务端时钟() {
    let transport = ScriptedSignin::new([today_json(0), today_json(0)], [])
        .with_date_header("Wed, 28 Oct 2026 00:00:00 GMT");
    let (mut client, root) = build_client("warmup", transport.clone());

    let _ = client.signin_today().await.expect("首次拉取今日课程");
    assert_eq!(transport.login_calls(), 1);

    let warmup = client.signin_warmup().await.expect("预热会话").data;
    assert_eq!(transport.login_calls(), 2, "预热应清理旧凭据并重新握手");
    assert!(warmup.clock_offset_ms.is_some());
    assert_eq!(client.signin_clock_offset_ms(), warmup.clock_offset_ms);
    assert_eq!(warmup.classes.len(), 1);

    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test(start_paused = true)]
async fn 提交超时先复查状态并在未签上时有限重试直至成功() {
    let transport = ScriptedSignin::new(
        [
            today_json(0), // attempt 0 权威复核
            today_json(0), // attempt 0 超时后复查仍未签到
            today_json(0), // attempt 1 权威复核
        ],
        [
            SubmitOutcome::Timeout,
            SubmitOutcome::Response(
                200,
                r#"{"STATUS":0,"ERRMSG":"ok","result":{"stuSignStatus":1}}"#.to_owned(),
            ),
        ],
    );
    let (mut client, root) = build_client("timeout-retry-ok", transport.clone());

    let result = client
        .signin_perform(SCHEDULE_ID)
        .await
        .expect("第二次尝试应签到成功")
        .data;

    assert!(result.success);
    assert_eq!(transport.write_calls(), 2);
    assert_eq!(client.signin_retry_attempt(), 0);
    let diagnostics = client.signin_diagnostics();
    assert!(diagnostics.iter().any(|d| d.stage == "submit" && d.attempt == 0));
    assert!(diagnostics.iter().any(|d| d.stage == "submit" && d.attempt == 1));

    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test(start_paused = true)]
async fn 提交超时最多重试三次且超过上限停止() {
    let transport = ScriptedSignin::new(
        [
            today_json(0),
            today_json(0),
            today_json(0),
            today_json(0),
            today_json(0),
            today_json(0),
            today_json(0),
            today_json(0),
        ],
        [
            SubmitOutcome::Timeout,
            SubmitOutcome::Timeout,
            SubmitOutcome::Timeout,
            SubmitOutcome::Timeout,
        ],
    );
    let (mut client, root) = build_client("timeout-retry-cap", transport.clone());

    let error = client
        .signin_perform(SCHEDULE_ID)
        .await
        .expect_err("全部超时后应停止重试");

    assert_eq!(error.code, ErrorCode::OutcomeUnknown);
    assert_eq!(transport.write_calls(), 4, "首次提交 + 最多 3 次重试");

    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn 结果未知时自动复查今日课程若已签上则升级为成功() {
    let transport = ScriptedSignin::new(
        [
            today_json(0), // 提交前复核：未签到
            today_json(1), // 结果未知后自动拉取今日课程：已签上！
        ],
        [SubmitOutcome::Response(200, "not-json".to_owned())],
    );
    let (mut client, root) = build_client("unknown-recheck-signed", transport.clone());

    let result = client
        .signin_perform(SCHEDULE_ID)
        .await
        .expect("复查确认已签到应返回成功")
        .data;

    assert!(result.success);
    assert_eq!(transport.write_calls(), 1, "不得重复发起写请求");

    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn 业务拒绝立即停止重试并记录脱敏诊断日志() {
    let transport = ScriptedSignin::new(
        [today_json(0)],
        [SubmitOutcome::Response(
            200,
            r#"{"STATUS":0,"ERRMSG":"路由校验失败 sessionId=secret-safe","result":{"stuSignStatus":0}}"#
                .to_owned(),
        )],
    );
    let (mut client, root) = build_client("business-rejected-diag", transport.clone());

    let result = client
        .signin_perform(SCHEDULE_ID)
        .await
        .expect("业务拒绝应作为确定结果返回")
        .data;

    assert!(!result.success);
    assert_eq!(result.message, "上课失败：路由校验失败 [REDACTED]");
    assert_eq!(transport.write_calls(), 1, "业务拒绝必须立即停止重试");

    let diagnostics = client.signin_diagnostics();
    let submit_diag = diagnostics
        .iter()
        .find(|d| d.stage == "submit")
        .expect("应记录提交阶段脱敏诊断");
    assert_eq!(submit_diag.route, "direct");
    assert_eq!(submit_diag.http_status, Some(200));
    assert_eq!(submit_diag.upstream_code.as_deref(), Some("0"));
    assert_eq!(submit_diag.stu_sign_status.as_deref(), Some("0"));
    assert!(
        submit_diag
            .hint
            .as_deref()
            .is_some_and(|h| h.contains("路由校验失败") && !h.contains("secret-safe"))
    );

    let _ = std::fs::remove_dir_all(root);
}
