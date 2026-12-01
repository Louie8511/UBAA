//! 课堂签到时钟校准、响应解析、错误脱敏与诊断记录辅助。

use std::sync::LazyLock;
use std::time::SystemTime;

use chrono::{DateTime, NaiveDateTime};
use regex::Regex;
use serde_json::Value;

use crate::domain::{ConnectionMode, SigninActionResult, SigninDiagnosticEntry};
use crate::error::UbaaError;
use crate::ports::HttpResponse;
use crate::runtime::ClientRuntime;

static SECRET_KV_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)\b(?:token|session[_-]?id|jsessionid|cookie|set-cookie|password|passwd|secret|auth|authorization|ticket|phone|loginname|userid)\s*[:=]\s*[^\s,;&"')\]}]+"#,
    )
    .expect("静态脱敏键值正则有效")
});

static URL_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"https?://[^\s,;"')\]}]+"#).expect("静态 URL 脱敏正则有效")
});

static EMAIL_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+").expect("静态邮箱脱敏正则有效")
});

const MAX_HINT_CHARS: usize = 120;

pub(super) enum ActionParseOutcome {
    Success,
    BusinessRejected(Option<String>),
    Unknown(UbaaError),
}

pub(super) struct DetailedActionParse {
    pub(super) upstream_code: Option<String>,
    pub(super) stu_sign_status: Option<String>,
    pub(super) hint: Option<String>,
    pub(super) outcome: ActionParseOutcome,
}

/// 获取当前本机 Unix 毫秒时间戳。
pub(super) fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |duration| {
            i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
        })
}

/// 解析 HTTP `Date` 响应头（兼容 IMF-fixdate / RFC 2822 / RFC 3339）为 Unix 毫秒时间戳。
pub(crate) fn parse_http_date_ms(header_value: &str) -> Option<i64> {
    let trimmed = header_value.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, "%a, %d %b %Y %H:%M:%S GMT") {
        return Some(naive.and_utc().timestamp_millis());
    }
    if let Ok(parsed) = DateTime::parse_from_rfc2822(trimmed) {
        return Some(parsed.timestamp_millis());
    }
    if let Ok(parsed) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(parsed.timestamp_millis());
    }
    None
}

/// 从上游响应的 `Date` 头计算 `server_ms - local_midpoint_ms` 并存入当前路线状态。
pub(super) fn calibrate_clock_from_response(
    runtime: &ClientRuntime,
    response: &HttpResponse,
    before_ms: i64,
    after_ms: i64,
) -> Option<i64> {
    let raw_date = response.header_first("date")?;
    let server_ms = parse_http_date_ms(raw_date)?;
    let rtt_half = after_ms.saturating_sub(before_ms) / 2;
    let midpoint_ms = before_ms.saturating_add(rtt_half);
    let offset_ms = server_ms.saturating_sub(midpoint_ms);
    runtime
        .feature_state()
        .signin_telemetry
        .set_clock_offset_ms(offset_ms);
    Some(offset_ms)
}

/// 根据已校准的服务器时钟偏差推算当前服务器 `SystemTime`。
pub(super) fn calibrated_now(runtime: &ClientRuntime) -> SystemTime {
    let now = SystemTime::now();
    let Some(offset_ms) = runtime.feature_state().signin_telemetry.clock_offset_ms() else {
        return now;
    };
    if offset_ms >= 0 {
        let delta = std::time::Duration::from_millis(offset_ms.unsigned_abs());
        now.checked_add(delta).unwrap_or(now)
    } else {
        let delta = std::time::Duration::from_millis(offset_ms.unsigned_abs());
        now.checked_sub(delta).unwrap_or(now)
    }
}

/// 清洗并脱敏服务端提示文本，剔除控制字符、URL、邮箱与令牌键值。
pub(crate) fn sanitize_signin_hint(raw: &str) -> Option<String> {
    let cleaned = raw
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let without_urls = URL_PATTERN.replace_all(&collapsed, "[REDACTED]");
    let without_kv = SECRET_KV_PATTERN.replace_all(&without_urls, "[REDACTED]");
    let without_email = EMAIL_PATTERN.replace_all(&without_kv, "[REDACTED]");
    let bounded = without_email
        .chars()
        .take(MAX_HINT_CHARS)
        .collect::<String>();
    let trimmed = bounded.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn meaningful_rejection_reason(hint: Option<&str>) -> Option<String> {
    let text = hint?.trim();
    if text.is_empty()
        || text.eq_ignore_ascii_case("ok")
        || text.eq_ignore_ascii_case("success")
    {
        None
    } else {
        Some(text.to_owned())
    }
}

fn extract_raw_hint(object: &serde_json::Map<String, Value>) -> Option<&str> {
    for key in ["ERRMSG", "errmsg", "message", "msg", "MESSAGE", "MSG"] {
        if let Some(text) = object.get(key).and_then(Value::as_str)
            && !text.trim().is_empty()
        {
            return Some(text);
        }
    }
    if let Some(result_obj) = object.get("result").and_then(Value::as_object) {
        for key in ["ERRMSG", "errmsg", "message", "msg", "reason"] {
            if let Some(text) = result_obj.get(key).and_then(Value::as_str)
                && !text.trim().is_empty()
            {
                return Some(text);
            }
        }
    }
    None
}

fn scalar_code_label(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::Number(number) => number.as_i64().map(|v| v.to_string()),
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.eq_ignore_ascii_case("success") {
                Some("success".to_owned())
            } else {
                trimmed.parse::<i64>().ok().map(|v| v.to_string())
            }
        }
        _ => None,
    }
}

/// 解析 `stu_auto_sign.action` 响应体，同时返回脱敏诊断摘要与明确业务结论。
pub(super) fn parse_action_response_detailed(body: &[u8]) -> DetailedActionParse {
    let value: Value = match serde_json::from_slice(body) {
        Ok(value) => value,
        Err(cause) => {
            return DetailedActionParse {
                upstream_code: None,
                stu_sign_status: None,
                hint: Some("non_json_response".to_owned()),
                outcome: ActionParseOutcome::Unknown(
                    super::write_outcome_unknown().with_json_error(&cause, body),
                ),
            };
        }
    };
    let Some(object) = value.as_object() else {
        return DetailedActionParse {
            upstream_code: None,
            stu_sign_status: None,
            hint: Some("non_object_json".to_owned()),
            outcome: ActionParseOutcome::Unknown(super::write_outcome_unknown()),
        };
    };
    let raw_status = object.get("STATUS");
    let upstream_code = scalar_code_label(raw_status);
    let raw_sign_status = object
        .get("result")
        .and_then(Value::as_object)
        .and_then(|res| res.get("stuSignStatus"));
    let stu_sign_status = scalar_code_label(raw_sign_status);
    let hint = extract_raw_hint(object).and_then(sanitize_signin_hint);

    let Some(status) = raw_status.and_then(super::action_status) else {
        return DetailedActionParse {
            upstream_code,
            stu_sign_status,
            hint,
            outcome: ActionParseOutcome::Unknown(super::write_outcome_unknown()),
        };
    };

    if matches!(status, 0 | 200) {
        let Some(sign_status) = raw_sign_status.and_then(super::integer_value) else {
            return DetailedActionParse {
                upstream_code,
                stu_sign_status,
                hint,
                outcome: ActionParseOutcome::Unknown(super::write_outcome_unknown()),
            };
        };
        match sign_status {
            1 => DetailedActionParse {
                upstream_code,
                stu_sign_status,
                hint,
                outcome: ActionParseOutcome::Success,
            },
            0 => DetailedActionParse {
                upstream_code,
                stu_sign_status,
                outcome: ActionParseOutcome::BusinessRejected(meaningful_rejection_reason(
                    hint.as_deref(),
                )),
                hint,
            },
            _ => DetailedActionParse {
                upstream_code,
                stu_sign_status,
                hint,
                outcome: ActionParseOutcome::Unknown(super::write_outcome_unknown()),
            },
        }
    } else {
        DetailedActionParse {
            upstream_code,
            stu_sign_status,
            outcome: ActionParseOutcome::BusinessRejected(meaningful_rejection_reason(
                hint.as_deref(),
            )),
            hint,
        }
    }
}

pub(super) fn into_action_result(parsed: DetailedActionParse) -> crate::error::Result<SigninActionResult> {
    match parsed.outcome {
        ActionParseOutcome::Success => Ok(SigninActionResult {
            code: 200,
            success: true,
            message: "上课成功".to_owned(),
        }),
        ActionParseOutcome::BusinessRejected(reason) => Ok(SigninActionResult {
            code: 400,
            success: false,
            message: match reason {
                Some(reason) => format!("上课失败：{reason}"),
                None => "上课未完成".to_owned(),
            },
        }),
        ActionParseOutcome::Unknown(error) => Err(error),
    }
}

pub(super) const fn route_wire_name(mode: ConnectionMode) -> &'static str {
    match mode {
        ConnectionMode::Direct => "direct",
        ConnectionMode::WebVpn => "webvpn",
    }
}

/// 记录脱敏签到诊断至路线缓冲并发出受控 `ubaa::signin` 结构化事件。
pub(super) fn record_signin_diagnostic(
    runtime: &ClientRuntime,
    stage: &'static str,
    attempt: u32,
    http_status: Option<u16>,
    upstream_code: Option<String>,
    stu_sign_status: Option<String>,
    hint: Option<String>,
) {
    let route = route_wire_name(runtime.mode()).to_owned();
    let safe_hint = hint.as_deref().and_then(sanitize_signin_hint);
    tracing::info!(
        target: "ubaa::signin",
        route = route.as_str(),
        stage = stage,
        attempt = attempt,
        http_status = http_status.unwrap_or(0),
        upstream_code = upstream_code.as_deref().unwrap_or("-"),
        stu_sign_status = stu_sign_status.as_deref().unwrap_or("-"),
        upstream_hint = safe_hint.as_deref().unwrap_or("-"),
        "课堂签到诊断"
    );
    runtime
        .feature_state()
        .signin_telemetry
        .push_diagnostic(SigninDiagnosticEntry {
            route,
            stage: stage.to_owned(),
            attempt,
            http_status,
            upstream_code,
            stu_sign_status,
            hint: safe_hint,
        });
}
