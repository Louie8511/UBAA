use serde::{Deserialize, Serialize};

use super::ActionEligibility;

/// 一条 iClass 课堂签到状态。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SigninClass {
    /// 上游课程安排标识。
    pub course_id: String,
    /// 课程显示名称。
    pub course_name: String,
    /// 上课开始时间。
    pub class_begin_time: String,
    /// 上课结束时间。
    pub class_end_time: String,
    /// 上游原始签到状态；缺失或畸形时为 `None`，不得推断为未签到。
    pub sign_status: Option<i32>,
    /// Core 根据今日响应判定的签到资格；`Unknown` 必须按拒绝处理。
    pub signin_eligibility: ActionEligibility,
    /// Core 已核对的课程安排目标；空标识不会成为写目标。
    pub signin_target: Option<String>,
}

/// 供扫码客户端使用的课堂签到二维码内容。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SigninQr {
    /// 由扫码客户端打开的签到地址。
    pub content: String,
    /// 应用偏移后的毫秒时间戳。
    pub timestamp: i64,
}

/// 课堂签到写操作结果。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SigninActionResult {
    pub code: i32,
    pub success: bool,
    pub message: String,
}

/// 课堂签到会话预热与服务器时钟校准结果。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SigninWarmupResult {
    /// 由上游 HTTP `Date` 响应头计算的时钟偏差（`server_ms - local_ms`）。
    pub clock_offset_ms: Option<i64>,
    /// 预热期间同步核验的今日课程列表。
    pub classes: Vec<SigninClass>,
}

/// 脱敏后的课堂签到诊断日志条目（不含账号、会话、Cookie 或课程隐私标识）。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SigninDiagnosticEntry {
    /// 请求经过的路线（`direct` 或 `webvpn`）。
    pub route: String,
    /// 诊断所处阶段（`warmup`、`preflight`、`submit`、`recheck`）。
    pub stage: String,
    /// 当前尝试次数（从 `1` 开始计数）。
    pub attempt: u32,
    /// HTTP 状态码；传输异常未收到响应时为空。
    pub http_status: Option<u16>,
    /// 服务端顶层 `STATUS` 值摘要。
    pub upstream_code: Option<String>,
    /// 服务端 `result.stuSignStatus` 值摘要。
    pub stu_sign_status: Option<String>,
    /// 脱敏后的服务端提示文本或传输分类原因。
    pub hint: Option<String>,
}
