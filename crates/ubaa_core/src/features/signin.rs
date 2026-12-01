//! 课堂签到只读查询的冻结响应解析。
#![allow(clippy::missing_errors_doc)]

use serde::Deserialize;
use serde_json::Value;

use crate::domain::{
    ActionEligibility, ConnectionMode, SigninActionResult, SigninClass, SigninQr,
    SigninWarmupResult,
};
use crate::error::{ErrorCode, ErrorKind, Result, UbaaError};
use crate::ports::HttpRequest;

pub(crate) mod support;

const SIGNIN_ENTRY_URL: &str = "https://iclass.buaa.edu.cn:8346/?type=jumpMyCenter";
const SIGNIN_LOGIN_URL: &str = "https://iclass.buaa.edu.cn:8347/app/user/login.action";
const SIGNIN_TODAY_URL: &str =
    "https://iclass.buaa.edu.cn:8347/app/course/get_stu_course_sched.action";
const REDIRECT_LIMIT: usize = 8;
pub(crate) const MAX_SIGNIN_TIMEOUT_RETRIES: u32 = 3;
const SIGNIN_RETRY_BACKOFF: std::time::Duration = std::time::Duration::from_millis(2_500);

pub(crate) use crate::internal::route_state::SigninCredential;

#[derive(Deserialize)]
struct LoginResponse {
    #[serde(rename = "STATUS")]
    status: Value,
    result: Option<LoginResult>,
}

#[derive(Deserialize)]
struct LoginResult {
    id: String,
    #[serde(default, rename = "sessionId")]
    session_id: Option<String>,
}

#[derive(Deserialize)]
struct Response {
    #[serde(rename = "STATUS")]
    status: Value,
    #[serde(default)]
    result: Vec<Row>,
}

#[derive(Deserialize)]
struct Row {
    id: String,
    #[serde(rename = "courseName")]
    course_name: String,
    #[serde(rename = "classBeginTime")]
    class_begin_time: String,
    #[serde(rename = "classEndTime")]
    class_end_time: String,
    #[serde(default, rename = "signStatus")]
    sign_status: Value,
}

/// 解析旧版 iClass 今日课程响应，不向调用方暴露上游包装字段。
pub fn parse_today(body: &str) -> Result<Vec<SigninClass>> {
    let response: Response = serde_json::from_str(body)
        .map_err(|cause| parse_error().with_json_error(&cause, body.as_bytes()))?;
    if empty_result(&response.status) {
        return Ok(Vec::new());
    }
    if !success(&response.status) {
        return Err(UbaaError::new(
            ErrorCode::UpstreamChanged,
            ErrorKind::Upstream,
            false,
            "每日课程响应返回了非成功状态",
        )
        .with_diagnostic("today_courses", "business_status_rejected")
        .with_business_response(body.as_bytes(), None, "STATUS"));
    }
    Ok(response.result.into_iter().map(map_row).collect())
}

/// 使用当前路线查询今日课堂签到状态。
pub(crate) async fn get_today(
    runtime: &mut crate::runtime::ClientRuntime,
) -> Result<Vec<SigninClass>> {
    get_today_once(runtime, true, None).await
}

pub(crate) async fn get_today_for_date(
    runtime: &mut crate::runtime::ClientRuntime,
    date: &str,
) -> Result<Vec<SigninClass>> {
    get_today_once(runtime, true, Some(date)).await
}

/// 预热当前路线的 iClass 业务会话，并同步校准服务器时钟偏差。
pub(crate) async fn warmup_signin(
    runtime: &mut crate::runtime::ClientRuntime,
) -> Result<SigninWarmupResult> {
    runtime.feature_state().signin.clear_credential();
    let classes = match get_today(runtime).await {
        Ok(classes) => classes,
        Err(error) => {
            support::record_signin_diagnostic(
                runtime,
                "warmup",
                1,
                error.diagnostic().status,
                error.diagnostic().upstream_code.map(|code| code.to_string()),
                None,
                Some(format!("warmup_failed:{:?}", error.code)),
            );
            return Err(error);
        }
    };
    let clock_offset_ms = runtime.feature_state().signin_telemetry.clock_offset_ms();
    support::record_signin_diagnostic(
        runtime,
        "warmup",
        1,
        Some(200),
        Some("0".to_owned()),
        None,
        Some("session_warmed".to_owned()),
    );
    Ok(SigninWarmupResult {
        clock_offset_ms,
        classes,
    })
}

/// 只读复核唯一课程安排及其当前签到资格。
pub(crate) async fn preflight_signin(
    runtime: &mut crate::runtime::ClientRuntime,
    course_id: &str,
) -> Result<SigninClass> {
    validate_course_id(course_id)?;
    let matches = get_today(runtime)
        .await?
        .into_iter()
        .filter(|class| class.signin_target.as_deref() == Some(course_id))
        .collect::<Vec<_>>();
    let [class] = matches.as_slice() else {
        return if matches.is_empty() {
            Err(unavailable("今日课程目标已变化，请刷新后重新准备"))
        } else {
            Err(upstream_error("今日课程响应包含重复课程安排标识"))
        };
    };
    match class.signin_eligibility {
        ActionEligibility::Allowed => Ok(class.clone()),
        ActionEligibility::Denied => Err(unavailable("该课程当前不可重复上课")),
        ActionEligibility::Unknown => Err(upstream_error("每日课程资格缺少必要字段")),
    }
}

enum RecheckStatus {
    Signed,
    Unsigned,
    TimedOut,
    Inconclusive,
}

fn is_network_timeout(error: &UbaaError) -> bool {
    error.code == ErrorCode::Timeout && error.kind == ErrorKind::Network
}

async fn recheck_today_status(
    runtime: &mut crate::runtime::ClientRuntime,
    course_id: &str,
    attempt: u32,
) -> RecheckStatus {
    match get_today(runtime).await {
        Ok(classes) => {
            let matched = classes
                .into_iter()
                .filter(|class| {
                    class.signin_target.as_deref() == Some(course_id)
                        || class.course_id == course_id
                })
                .collect::<Vec<_>>();
            if let [class] = matched.as_slice() {
                match class.sign_status {
                    Some(1) => {
                        support::record_signin_diagnostic(
                            runtime,
                            "recheck",
                            attempt,
                            Some(200),
                            Some("0".to_owned()),
                            Some("1".to_owned()),
                            Some("confirmed_signed".to_owned()),
                        );
                        RecheckStatus::Signed
                    }
                    Some(0) => {
                        support::record_signin_diagnostic(
                            runtime,
                            "recheck",
                            attempt,
                            Some(200),
                            Some("0".to_owned()),
                            Some("0".to_owned()),
                            Some("still_unsigned".to_owned()),
                        );
                        RecheckStatus::Unsigned
                    }
                    _ => RecheckStatus::Inconclusive,
                }
            } else {
                RecheckStatus::Inconclusive
            }
        }
        Err(error) if is_network_timeout(&error) => {
            support::record_signin_diagnostic(
                runtime,
                "recheck",
                attempt,
                None,
                None,
                None,
                Some("recheck_timeout".to_owned()),
            );
            RecheckStatus::TimedOut
        }
        Err(_) => RecheckStatus::Inconclusive,
    }
}

/// 提交课堂签到请求。该接口有意保持低层；宿主调用前必须要求显式写操作确认。
///
/// - 网络超时（服务响应较慢）在核实尚未签上的前提下最多重试 3 次（间隔 2.5s）。
/// - 遇到明确业务拒绝时立即停止重试，并透传脱敏后的服务端原始原因。
/// - 遇到 `outcome_unknown` 时自动重新拉取今日课程复查是否已签上。
pub(crate) async fn perform_signin(
    runtime: &mut crate::runtime::ClientRuntime,
    course_id: &str,
) -> Result<SigninActionResult> {
    validate_course_id(course_id)?;
    runtime.feature_state().signin_telemetry.set_retry_attempt(0);
    let result = perform_signin_loop(runtime, course_id).await;
    runtime.feature_state().signin_telemetry.set_retry_attempt(0);
    result
}

async fn perform_signin_loop(
    runtime: &mut crate::runtime::ClientRuntime,
    course_id: &str,
) -> Result<SigninActionResult> {
    let mut sent_any = false;
    for retry in 0..=MAX_SIGNIN_TIMEOUT_RETRIES {
        let attempt = retry + 1;
        runtime
            .feature_state()
            .signin_telemetry
            .set_retry_attempt(retry);

        let classes = match get_today(runtime).await {
            Ok(classes) => classes,
            Err(error)
                if is_network_timeout(&error) && retry < MAX_SIGNIN_TIMEOUT_RETRIES =>
            {
                support::record_signin_diagnostic(
                    runtime,
                    "preflight",
                    attempt,
                    None,
                    None,
                    None,
                    Some("服务响应较慢，等待重试预检".to_owned()),
                );
                tokio::time::sleep(SIGNIN_RETRY_BACKOFF).await;
                continue;
            }
            Err(error) => {
                return if sent_any {
                    Err(write_outcome_unknown())
                } else {
                    Err(error)
                };
            }
        };

        let matches = classes
            .into_iter()
            .filter(|class| class.signin_target.as_deref() == Some(course_id))
            .collect::<Vec<_>>();
        let [class] = matches.as_slice() else {
            return if sent_any {
                Err(write_outcome_unknown())
            } else if matches.is_empty() {
                Err(unavailable("今日课程目标已变化，请刷新后重新准备"))
            } else {
                Err(upstream_error("今日课程响应包含重复课程安排标识"))
            };
        };
        match class.signin_eligibility {
            ActionEligibility::Allowed => {}
            ActionEligibility::Denied if sent_any => {
                support::record_signin_diagnostic(
                    runtime,
                    "recheck",
                    attempt,
                    Some(200),
                    Some("0".to_owned()),
                    Some("1".to_owned()),
                    Some("confirmed_signed_before_retry".to_owned()),
                );
                return Ok(SigninActionResult {
                    code: 200,
                    success: true,
                    message: "上课成功".to_owned(),
                });
            }
            ActionEligibility::Denied => return Err(unavailable("该课程当前不可重复上课")),
            ActionEligibility::Unknown => {
                return if sent_any {
                    Err(write_outcome_unknown())
                } else {
                    Err(upstream_error("每日课程资格缺少必要字段"))
                };
            }
        }

        let credential = match current_credential(runtime).await {
            Ok(credential) => credential,
            Err(error)
                if !sent_any
                    && is_network_timeout(&error)
                    && retry < MAX_SIGNIN_TIMEOUT_RETRIES =>
            {
                tokio::time::sleep(SIGNIN_RETRY_BACKOFF).await;
                continue;
            }
            Err(error) => {
                return if sent_any {
                    Err(write_outcome_unknown())
                } else {
                    Err(error)
                };
            }
        };
        let url = build_auto_signin_url(runtime.mode())?;
        let before_ms = support::now_epoch_ms();
        let submit_result = submit_signin(runtime, url, &credential, course_id).await;
        let after_ms = support::now_epoch_ms();
        sent_any = true;

        match submit_result {
            Err(error) if error.is_post_send_network_timeout() => {
                support::record_signin_diagnostic(
                    runtime,
                    "submit",
                    attempt,
                    None,
                    None,
                    None,
                    Some("服务响应较慢(提交超时)".to_owned()),
                );
                match recheck_today_status(runtime, course_id, attempt).await {
                    RecheckStatus::Signed => {
                        return Ok(SigninActionResult {
                            code: 200,
                            success: true,
                            message: "上课成功".to_owned(),
                        });
                    }
                    RecheckStatus::Unsigned | RecheckStatus::TimedOut
                        if retry < MAX_SIGNIN_TIMEOUT_RETRIES =>
                    {
                        tokio::time::sleep(SIGNIN_RETRY_BACKOFF).await;
                        continue;
                    }
                    _ => return Err(error),
                }
            }
            Err(error) if error.code == ErrorCode::OutcomeUnknown => {
                support::record_signin_diagnostic(
                    runtime,
                    "submit",
                    attempt,
                    None,
                    None,
                    None,
                    Some("transport_outcome_unknown".to_owned()),
                );
                if matches!(
                    recheck_today_status(runtime, course_id, attempt).await,
                    RecheckStatus::Signed
                ) {
                    return Ok(SigninActionResult {
                        code: 200,
                        success: true,
                        message: "上课成功".to_owned(),
                    });
                }
                return Err(error);
            }
            Err(error) => return Err(error),
            Ok(response) => {
                let _ = support::calibrate_clock_from_response(
                    runtime, &response, before_ms, after_ms,
                );
                if response.status != 200 || final_url_is_authentication(&response.final_url) {
                    let hint = if final_url_is_authentication(&response.final_url) {
                        "auth_redirect_after_send"
                    } else {
                        "non_200_http_status"
                    };
                    support::record_signin_diagnostic(
                        runtime,
                        "submit",
                        attempt,
                        Some(response.status),
                        None,
                        None,
                        Some(hint.to_owned()),
                    );
                    if matches!(
                        recheck_today_status(runtime, course_id, attempt).await,
                        RecheckStatus::Signed
                    ) {
                        return Ok(SigninActionResult {
                            code: 200,
                            success: true,
                            message: "上课成功".to_owned(),
                        });
                    }
                    return Err(write_outcome_unknown());
                }

                let parsed = support::parse_action_response_detailed(&response.body);
                support::record_signin_diagnostic(
                    runtime,
                    "submit",
                    attempt,
                    Some(response.status),
                    parsed.upstream_code.clone(),
                    parsed.stu_sign_status.clone(),
                    parsed.hint.clone(),
                );
                match support::into_action_result(parsed) {
                    Ok(action_result) => return Ok(action_result),
                    Err(unknown_err) => {
                        if matches!(
                            recheck_today_status(runtime, course_id, attempt).await,
                            RecheckStatus::Signed
                        ) {
                            return Ok(SigninActionResult {
                                code: 200,
                                success: true,
                                message: "上课成功".to_owned(),
                            });
                        }
                        return Err(unknown_err);
                    }
                }
            }
        }
    }
    Err(write_outcome_unknown())
}

/// 使用当前路线取时，生成扫码客户端可直接打开的地址。
pub(crate) async fn get_qr(
    runtime: &mut crate::runtime::ClientRuntime,
    course_id: &str,
    offset_ms: u32,
) -> Result<SigninQr> {
    validate_course_id(course_id)?;
    if offset_ms > 60_000 {
        return Err(UbaaError::new(
            ErrorCode::InvalidInput,
            ErrorKind::Input,
            false,
            "上课二维码时间偏移不能超过 60 秒",
        ));
    }
    super::require_session(runtime)?;
    let timestamp = qr_timestamp(&get_timestamp(runtime).await?, offset_ms)?;
    let content = build_signin_url(ConnectionMode::Direct, course_id, &timestamp.to_string())?;
    Ok(SigninQr { content, timestamp })
}

async fn get_timestamp(runtime: &mut crate::runtime::ClientRuntime) -> Result<Vec<u8>> {
    let timestamp_url = signin_checkin_url(
        runtime.mode(),
        "app/common/get_timestamp.action",
        "app/common/get_timestamp.action",
    )?;
    let timestamp = runtime.request(HttpRequest::get(timestamp_url)).await?;
    if timestamp.status != 200 {
        return Err(upstream_error("无法获取每日课程时间戳"));
    }
    Ok(timestamp.body)
}

fn qr_timestamp(body: &[u8], offset_ms: u32) -> Result<i64> {
    parse_timestamp(body)
        .map_err(|mut error| {
            error.code = ErrorCode::ParseError;
            error.kind = ErrorKind::Parse;
            error
        })?
        .parse::<i64>()
        .ok()
        .and_then(|timestamp| timestamp.checked_add(i64::from(offset_ms)))
        .ok_or_else(|| UbaaError::parse_error("上课二维码时间戳不是有效的毫秒整数"))
}

fn signin_checkin_url(
    mode: crate::domain::ConnectionMode,
    direct_path: &str,
    webvpn_path: &str,
) -> Result<String> {
    let upstream_url = match mode {
        crate::domain::ConnectionMode::WebVpn => {
            format!("https://iclass.buaa.edu.cn:8347/{webvpn_path}")
        }
        crate::domain::ConnectionMode::Direct => {
            format!("http://iclass.buaa.edu.cn:8081/{direct_path}")
        }
    };
    match mode {
        crate::domain::ConnectionMode::Direct => Ok(upstream_url),
        crate::domain::ConnectionMode::WebVpn => crate::connection::to_webvpn_url(&upstream_url),
    }
}

fn build_signin_url(
    mode: crate::domain::ConnectionMode,
    course_id: &str,
    timestamp: &str,
) -> Result<String> {
    let base_url = signin_checkin_url(
        mode,
        "eschool/app/course/stu_scan_sign.action",
        "app/course/stu_scan_sign.action",
    )?;
    let mut url = url::Url::parse(&base_url).map_err(|_| invalid_url())?;
    url.query_pairs_mut()
        .append_pair("courseSchedId", course_id)
        .append_pair("timestamp", timestamp);
    Ok(url.to_string())
}

fn build_auto_signin_url(mode: ConnectionMode) -> Result<String> {
    let upstream = "https://iclass.buaa.edu.cn:8181/app/course/stu_auto_sign.action";
    match mode {
        ConnectionMode::Direct => Ok(upstream.to_owned()),
        ConnectionMode::WebVpn => crate::connection::to_webvpn_url(upstream),
    }
}

fn build_signin_form(user_id: &str, course_id: &str) -> Vec<(&'static str, String)> {
    vec![
        ("id", user_id.into()),
        ("courseSchedId", course_id.into()),
        ("routerInfo", "02:00:00:00:00:00".into()),
        ("longitude", "0".into()),
        ("latitude", "0".into()),
        ("machineInfo", "Android".into()),
    ]
}

async fn submit_signin(
    runtime: &mut crate::runtime::ClientRuntime,
    url: String,
    credential: &SigninCredential,
    course_id: &str,
) -> Result<crate::ports::HttpResponse> {
    super::require_session(runtime)?;
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(build_signin_form(&credential.user_id, course_id))
        .finish()
        .into_bytes();
    let mut request = HttpRequest::post(url, body);
    request.headers.insert(
        "Content-Type".into(),
        "application/x-www-form-urlencoded".into(),
    );
    request
        .headers
        .insert("sessionId".into(), credential.session_id.clone());
    runtime.request_non_idempotent(request).await
}

fn parse_action_response(body: &[u8]) -> Result<SigninActionResult> {
    support::into_action_result(support::parse_action_response_detailed(body))
}

fn action_status(value: &Value) -> Option<i64> {
    if value.as_str() == Some("success") {
        Some(0)
    } else {
        integer_value(value)
    }
}

fn final_url_is_authentication(value: &str) -> bool {
    // 写已发送，无法验证落点时不能因成功 JSON 误报成功。
    let Ok(direct) = crate::connection::from_webvpn_url(value) else {
        return true;
    };
    let Ok(url) = url::Url::parse(&direct) else {
        return true;
    };
    url.host_str().is_some_and(|host| {
        host.eq_ignore_ascii_case("sso.buaa.edu.cn") || host.eq_ignore_ascii_case("d.buaa.edu.cn")
    })
}

fn parse_timestamp(body: &[u8]) -> Result<String> {
    let value: Value = serde_json::from_slice(body).map_err(|cause| {
        upstream_error("每日课程时间戳响应格式无效").with_json_error(&cause, body)
    })?;
    value
        .get("timestamp")
        .and_then(|value| match value {
            Value::String(text) => Some(text.trim().to_owned()),
            Value::Number(number) if number.is_i64() || number.is_u64() => Some(number.to_string()),
            _ => None,
        })
        .filter(|value| !value.is_empty())
        .ok_or_else(|| upstream_error("每日课程时间戳为空"))
}

fn build_today_request(
    base_url: &str,
    user_id: &str,
    session_id: &str,
    date: &str,
) -> Result<HttpRequest> {
    let mut url = url::Url::parse(base_url).map_err(|_| invalid_url())?;
    url.query_pairs_mut()
        .append_pair("id", user_id)
        .append_pair("dateStr", date);
    let mut request = HttpRequest::get(url.to_string());
    request
        .headers
        .insert("sessionId".into(), session_id.to_owned());
    Ok(request)
}

async fn get_today_once(
    runtime: &mut crate::runtime::ClientRuntime,
    allow_retry: bool,
    date: Option<&str>,
) -> Result<Vec<SigninClass>> {
    super::require_session(runtime)?;
    let credential = current_credential(runtime).await?;
    // 旧入口仍在每次认证后取当天日期；缓存入口固定同一次捕获的日期。
    let request_date = date.map_or_else(
        || crate::time::shanghai_compact_date(support::calibrated_now(runtime)),
        str::to_owned,
    );
    let request = build_today_request(
        &runtime.url(SIGNIN_TODAY_URL)?,
        &credential.user_id,
        &credential.session_id,
        &request_date,
    )?;
    let before_ms = support::now_epoch_ms();
    let response = runtime.request(request).await?;
    let after_ms = support::now_epoch_ms();
    let _ = support::calibrate_clock_from_response(runtime, &response, before_ms, after_ms);
    if response.status != 200 {
        return Err(upstream_error("每日课程查询服务暂时不可用"));
    }
    match parse_today(&super::body(&response))
        .map_err(|error| error.with_http_status(response.status))
    {
        Ok(classes) => Ok(classes),
        Err(error) if allow_retry && error.code == ErrorCode::UpstreamChanged => {
            runtime.feature_state().signin.clear_credential();
            Box::pin(get_today_once(runtime, false, date)).await
        }
        Err(error) => Err(error),
    }
}

async fn current_credential(
    runtime: &mut crate::runtime::ClientRuntime,
) -> Result<SigninCredential> {
    let state = runtime.feature_state();
    if let Some(credential) = state.signin.credential() {
        return Ok(credential);
    }
    let _guard = state.signin.login_guard().await;
    if let Some(credential) = state.signin.credential() {
        return Ok(credential);
    }
    let generation = state.signin.generation();
    let credential = login(runtime).await?;
    if !state
        .signin
        .store_credential(generation, credential.clone())
    {
        return Err(UbaaError::new(
            ErrorCode::InternalError,
            ErrorKind::Internal,
            true,
            "每日课程业务会话在登录期间已失效",
        ));
    }
    Ok(credential)
}

async fn login(runtime: &mut crate::runtime::ClientRuntime) -> Result<SigninCredential> {
    let login_name = resolve_login_name(runtime).await?;
    let mut url = url::Url::parse(&runtime.url(SIGNIN_LOGIN_URL)?).map_err(|_| invalid_url())?;
    url.query_pairs_mut()
        .append_pair("password", "")
        .append_pair("phone", &login_name)
        .append_pair("userLevel", "1")
        .append_pair("verificationType", "2")
        .append_pair("verificationUrl", "");
    let before_ms = support::now_epoch_ms();
    let response = runtime.request(HttpRequest::get(url.to_string())).await?;
    let after_ms = support::now_epoch_ms();
    let _ = support::calibrate_clock_from_response(runtime, &response, before_ms, after_ms);
    if response.status != 200 {
        return Err(upstream_error("无法建立每日课程业务会话"));
    }
    parse_login_credential(&response.body)
}

fn parse_login_credential(body: &[u8]) -> Result<SigninCredential> {
    let response: LoginResponse = serde_json::from_slice(body).map_err(|cause| {
        upstream_error("每日课程登录响应格式无效").with_json_error(&cause, body)
    })?;
    let result = response
        .result
        .filter(|_| success(&response.status))
        .ok_or_else(|| upstream_error("每日课程业务登录失败"))?;
    if result.id.trim().is_empty() {
        return Err(upstream_error("每日课程登录响应缺少会话字段"));
    }
    let session_id = result
        .session_id
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| upstream_error("每日课程登录响应缺少会话字段"))?;
    Ok(SigninCredential {
        user_id: result.id,
        session_id,
    })
}

async fn resolve_login_name(runtime: &mut crate::runtime::ClientRuntime) -> Result<String> {
    let mut direct_url = SIGNIN_ENTRY_URL.to_string();
    for _ in 0..REDIRECT_LIMIT {
        if let Some(login_name) = login_name_from_url(&direct_url) {
            return Ok(login_name);
        }
        let request_url = runtime.url(&direct_url)?;
        let before_ms = support::now_epoch_ms();
        let response = runtime.request(HttpRequest::get(request_url)).await?;
        let after_ms = support::now_epoch_ms();
        let _ = support::calibrate_clock_from_response(runtime, &response, before_ms, after_ms);
        let final_url = crate::connection::business_redirect_target(&response.final_url, "")?;
        ensure_login_host(&final_url)?;
        if let Some(login_name) = login_name_from_url(final_url.as_str()) {
            return Ok(login_name);
        }
        let location = response
            .header_first("location")
            .ok_or_else(|| upstream_error("每日课程登录跳转缺少目标地址"))?;
        let target = crate::connection::business_redirect_target(&response.final_url, location)?;
        ensure_login_host(&target)?;
        direct_url = target.to_string();
    }
    Err(upstream_error("每日课程登录跳转次数超过限制"))
}

fn login_name_from_url(value: &str) -> Option<String> {
    let url = url::Url::parse(value).ok()?;
    url.query_pairs()
        .find(|(key, _)| key.eq_ignore_ascii_case("loginName"))
        .map(|(_, value)| value.into_owned())
        .filter(|value| !value.trim().is_empty())
}

fn ensure_login_host(url: &url::Url) -> Result<()> {
    if crate::connection::is_valid_auth_target(url, &["iclass.buaa.edu.cn"], true, &[8346, 8347])
        || crate::connection::is_valid_auth_target(url, &["sso.buaa.edu.cn"], true, &[])
    {
        Ok(())
    } else {
        Err(upstream_error("每日课程登录跳转到未允许的主机"))
    }
}

#[track_caller]
fn invalid_url() -> UbaaError {
    upstream_error("每日课程服务地址无效")
}

#[track_caller]
fn upstream_error(message: &'static str) -> UbaaError {
    UbaaError::upstream_changed(message)
}

fn validate_course_id(course_id: &str) -> Result<()> {
    if course_id.trim().is_empty() {
        return Err(UbaaError::new(
            ErrorCode::InvalidInput,
            ErrorKind::Input,
            false,
            "课程编号不能为空",
        ));
    }
    Ok(())
}

#[track_caller]
fn unavailable(message: &'static str) -> UbaaError {
    UbaaError::new(ErrorCode::InvalidInput, ErrorKind::Input, true, message)
}

#[track_caller]
fn write_outcome_unknown() -> UbaaError {
    UbaaError::new(
        ErrorCode::OutcomeUnknown,
        ErrorKind::Upstream,
        false,
        "上课结果未知，请刷新今日状态后再决定是否重试",
    )
}

fn success(value: &Value) -> bool {
    matches!(value, Value::Number(number) if number.as_i64() == Some(0) || number.as_i64() == Some(200))
        || matches!(value, Value::String(text) if matches!(text.as_str(), "0" | "200" | "success"))
}

fn integer_value(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
}

fn empty_result(value: &Value) -> bool {
    matches!(value, Value::Number(number) if number.as_i64() == Some(2))
        || matches!(value, Value::String(text) if text == "2")
}

fn map_row(row: Row) -> SigninClass {
    let sign_status = match row.sign_status {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.parse::<i64>().ok(),
        _ => None,
    }
    .and_then(|value| i32::try_from(value).ok());
    let signin_target = (!row.id.trim().is_empty()).then(|| row.id.clone());
    let signin_eligibility = match (signin_target.as_ref(), sign_status) {
        (Some(_), Some(0)) => ActionEligibility::Allowed,
        (Some(_), Some(1)) => ActionEligibility::Denied,
        _ => ActionEligibility::Unknown,
    };
    SigninClass {
        course_id: row.id,
        course_name: row.course_name,
        class_begin_time: row.class_begin_time,
        class_end_time: row.class_end_time,
        sign_status,
        signin_eligibility,
        signin_target,
    }
}

#[track_caller]
fn parse_error() -> UbaaError {
    UbaaError::new(
        ErrorCode::ParseError,
        ErrorKind::Parse,
        false,
        "每日课程响应格式无效",
    )
}

#[cfg(test)]
mod contract_tests;

#[cfg(test)]
mod tests;
