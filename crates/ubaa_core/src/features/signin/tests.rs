use super::support::{
    into_action_result, parse_action_response_detailed, parse_http_date_ms, sanitize_signin_hint,
};
use super::{
    SIGNIN_LOGIN_URL, build_auto_signin_url, build_signin_form, build_signin_url,
    build_today_request, final_url_is_authentication, integer_value, parse_login_credential,
    parse_timestamp, signin_checkin_url,
};

#[test]
fn 签到二维码时间戳必须是可加偏移的整数() {
    for body in [
        br#"{"timestamp":1700000000000}"#.as_slice(),
        br#"{"timestamp":" 1700000000000 "}"#,
    ] {
        assert_eq!(super::qr_timestamp(body, 2_000).unwrap(), 1_700_000_002_000);
    }
    for body in [
        br#"{"timestamp":"invalid"}"#.as_slice(),
        br#"{"timestamp":1.5}"#,
        br#"{"timestamp":9223372036854775807}"#,
    ] {
        assert_eq!(
            super::qr_timestamp(body, 1).unwrap_err().code,
            crate::error::ErrorCode::ParseError,
        );
    }
}

#[test]
fn 直连与webvpn签到地址生成对齐冻结旧版() {
    let direct_ts = signin_checkin_url(
        crate::domain::ConnectionMode::Direct,
        "app/common/get_timestamp.action",
        "app/common/get_timestamp.action",
    )
    .expect("直连时间戳地址应可构造");
    assert_eq!(
        direct_ts,
        "http://iclass.buaa.edu.cn:8081/app/common/get_timestamp.action"
    );

    let direct_sign = build_signin_url(
        crate::domain::ConnectionMode::Direct,
        "course-123",
        "1700000000000",
    )
    .expect("直连上课提交地址应可构造");
    assert_eq!(
        direct_sign,
        "http://iclass.buaa.edu.cn:8081/eschool/app/course/stu_scan_sign.action?courseSchedId=course-123&timestamp=1700000000000"
    );

    let vpn_ts = signin_checkin_url(
        crate::domain::ConnectionMode::WebVpn,
        "app/common/get_timestamp.action",
        "app/common/get_timestamp.action",
    )
    .expect("WebVPN 时间戳地址应可构造");
    let vpn_ts_direct = crate::connection::from_webvpn_url(&vpn_ts).expect("WebVPN 应可反向解码");
    assert_eq!(
        vpn_ts_direct,
        "https://iclass.buaa.edu.cn:8347/app/common/get_timestamp.action"
    );

    let vpn_sign = build_signin_url(
        crate::domain::ConnectionMode::WebVpn,
        "course-123",
        "1700000000000",
    )
    .expect("WebVPN 上课提交地址应可构造");
    let vpn_sign_direct =
        crate::connection::from_webvpn_url(&vpn_sign).expect("WebVPN 应可反向解码");
    assert_eq!(
        vpn_sign_direct,
        "https://iclass.buaa.edu.cn:8347/app/course/stu_scan_sign.action?courseSchedId=course-123&timestamp=1700000000000"
    );
    assert!(!vpn_sign_direct.contains("eschool"));
}

#[test]
fn 今日查询请求匹配冻结方法和会话头() {
    let request = build_today_request(
        "https://iclass.buaa.edu.cn:8347/app/course/get_stu_course_sched.action",
        "student-safe",
        "session-safe",
        "20260829",
    )
    .expect("今日查询请求应可构造");
    assert_eq!(request.method, crate::ports::HttpMethod::Get);
    assert_eq!(
        request.headers.get("sessionId").map(String::as_str),
        Some("session-safe")
    );
    assert!(!request.headers.contains_key("Sessionid"));
    let url = url::Url::parse(&request.url).expect("请求 URL 应有效");
    assert_eq!(
        url.query_pairs().find(|(k, _)| k == "id").unwrap().1,
        "student-safe"
    );
    assert_eq!(
        url.query_pairs().find(|(k, _)| k == "dateStr").unwrap().1,
        "20260829"
    );
}

#[test]
fn 时间戳读取冻结的_json字段() {
    assert_eq!(
        parse_timestamp(br#"{"timestamp":"1700000000000"}"#).unwrap(),
        "1700000000000"
    );
    assert!(parse_timestamp(br"1700000000000").is_err());
}

#[test]
fn 签到业务登录使用冻结旧版入口() {
    assert_eq!(
        SIGNIN_LOGIN_URL,
        "https://iclass.buaa.edu.cn:8347/app/user/login.action"
    );
}

#[test]
fn stu_auto_sign提交使用8181且不带查询串() {
    let direct =
        build_auto_signin_url(crate::domain::ConnectionMode::Direct).expect("直连提交地址应可构造");
    assert_eq!(
        direct,
        "https://iclass.buaa.edu.cn:8181/app/course/stu_auto_sign.action"
    );
    let webvpn = build_auto_signin_url(crate::domain::ConnectionMode::WebVpn)
        .expect("WebVPN 提交地址应可构造");
    assert_eq!(
        crate::connection::from_webvpn_url(&webvpn).expect("WebVPN 地址应可反向解码"),
        direct
    );
}

#[test]
fn stu_auto_sign表单包含六个固定字段() {
    assert_eq!(
        build_signin_form("user-safe", "schedule-safe"),
        vec![
            ("id", "user-safe".to_owned()),
            ("courseSchedId", "schedule-safe".to_owned()),
            ("routerInfo", "02:00:00:00:00:00".to_owned()),
            ("longitude", "0".to_owned()),
            ("latitude", "0".to_owned()),
            ("machineInfo", "Android".to_owned()),
        ]
    );
}

#[test]
fn 签到结果把所有_sso_落点判定为认证失效以防止误报成功() {
    assert!(final_url_is_authentication("not a URL"));
    assert!(final_url_is_authentication(
        "https://d.buaa.edu.cn/wengine-vpn/cookie"
    ));
    assert!(final_url_is_authentication(
        "https://sso.buaa.edu.cn/login?execution=fixture"
    ));
    assert!(final_url_is_authentication(
        "https://user@sso.buaa.edu.cn/login"
    ));
    assert!(final_url_is_authentication(
        "https://sso.buaa.edu.cn:8443/login"
    ));
    assert!(!final_url_is_authentication(
        "https://sso.buaa.edu.cn.evil.example/login"
    ));
    assert!(!final_url_is_authentication(
        "https://iclass.buaa.edu.cn/login"
    ));
}

#[test]
fn 登录响应包含会话标识时优先使用服务端会话() {
    let credential = parse_login_credential(
        r#"{"STATUS":"0","result":{"id":"user-1","sessionId":"session-1"}}"#.as_bytes(),
    )
    .expect("包含会话标识的响应应可解析");
    assert_eq!(credential.user_id, "user-1");
    assert_eq!(credential.session_id, "session-1");
}

#[test]
fn 状态二表示今日没有课程() {
    let classes = super::parse_today(r#"{"STATUS":"2"}"#).expect("空课程状态应成功");
    assert_eq!(classes.len(), 0);
}

#[test]
fn 签到写响应的数字字符串状态保持兼容() {
    assert_eq!(integer_value(&serde_json::json!("200")), Some(200));
    assert_eq!(integer_value(&serde_json::json!("1")), Some(1));
}

#[test]
fn 签到业务失败保留状态和阶段() {
    let error = super::parse_today(r#"{"STATUS":"401","message":"合成会话失效"}"#).unwrap_err();
    assert_eq!(error.diagnostic().upstream_code, Some(401));
    assert_eq!(error.diagnostic().stage.as_deref(), Some("today_courses"));
}

#[test]
fn 解析服务端_http_date_头以校准时钟偏差() {
    let ms = parse_http_date_ms("Wed, 21 Oct 2015 07:28:00 GMT").expect("IMF-fixdate 应可解析");
    assert_eq!(ms, 1_445_412_480_000);
    let rfc3339 = parse_http_date_ms("2026-10-28T00:00:00Z").expect("RFC3339 应可解析");
    assert_eq!(rfc3339, 1_793_145_600_000);
    assert!(parse_http_date_ms("invalid-date").is_none());
}

#[test]
fn 业务拒绝提示透传原因但严格脱敏凭据和链接() {
    let cleaned = sanitize_signin_hint(
        "不在签到时间范围内 token=secret-safe@example.test https://iclass.buaa.edu.cn/path\n",
    )
    .expect("应保留安全提示");
    assert!(cleaned.contains("不在签到时间范围内"));
    assert!(!cleaned.contains("secret-safe"));
    assert!(!cleaned.contains("https://"));
    assert!(!cleaned.chars().any(char::is_control));

    let parsed = parse_action_response_detailed(
        r#"{"STATUS":"0","ERRMSG":"设备信息校验未通过","result":{"stuSignStatus":"0"}}"#
            .as_bytes(),
    );
    let result = into_action_result(parsed.outcome).expect("明确业务拒绝应作为确定结果返回");
    assert!(!result.success);
    assert_eq!(result.message, "上课失败：设备信息校验未通过");
}
