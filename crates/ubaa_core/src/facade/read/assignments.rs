//! 签到、SPOC 与希冀作业只读入口。

use std::sync::Arc;

use crate::domain::{
    JudgeAssignmentDetail, JudgeAssignmentKey, JudgeAssignmentSummary, JudgeAssignmentsDiagnostics,
    ReadonlyFeature, SigninClass, SigninDiagnosticEntry, SigninQr, SigninWarmupResult,
    SpocAssignmentDetail, SpocAssignments, SpocAssignmentsDiagnostics,
};

use super::super::client::UbaaClient;
use super::super::types::{Operation, RoutedResult};

/// 无阻塞读取签到时钟校准、重试进度与脱敏诊断的只读观察句柄。
#[derive(Clone, Debug)]
pub struct SigninTelemetryObserver {
    direct: Arc<crate::internal::route_state::RouteFeatureState>,
    webvpn: Arc<crate::internal::route_state::RouteFeatureState>,
}

impl SigninTelemetryObserver {
    /// 读取最近一次校准的 iClass 时钟偏差（毫秒）。
    #[must_use]
    pub fn clock_offset_ms(&self) -> Option<i64> {
        self.direct
            .signin_telemetry
            .clock_offset_ms()
            .or_else(|| self.webvpn.signin_telemetry.clock_offset_ms())
    }

    /// 读取当前活跃的超时重试序号（未在重试时为 `0`）。
    #[must_use]
    pub fn retry_attempt(&self) -> u32 {
        let direct = self.direct.signin_telemetry.retry_attempt();
        if direct > 0 {
            direct
        } else {
            self.webvpn.signin_telemetry.retry_attempt()
        }
    }

    /// 导出当前路线内存中的脱敏课堂签到诊断记录。
    #[must_use]
    pub fn diagnostics(&self) -> Vec<SigninDiagnosticEntry> {
        let mut items = self.direct.signin_telemetry.diagnostics();
        items.extend(self.webvpn.signin_telemetry.diagnostics());
        items
    }

    /// 导出当前进程内存中的脱敏课堂签到诊断 JSON。
    #[must_use]
    pub fn export_json(&self) -> String {
        serde_json::json!({
            "clock_offset_ms": self.clock_offset_ms(),
            "active_retry_attempt": self.retry_attempt(),
            "entries": self.diagnostics(),
        })
        .to_string()
    }
}

impl UbaaClient {
    /// 通过签到功能路由查询今日课堂签到状态。
    ///
    /// # Errors
    ///
    /// 路线解析、会话校验、上游请求或响应解析失败时返回错误。
    pub async fn signin_today(&mut self) -> RoutedResult<Vec<SigninClass>> {
        let resolution = self.resolve_operation(Operation::Feature(ReadonlyFeature::Signin))?;
        let (resolution, result) = crate::facade::routing::read_with_fallback!(
            self,
            resolution,
            crate::features::signin::get_today(self.runtime_for(resolution.mode)).await
        );
        self.finish_routed(resolution, result)
    }

    /// 预热课堂签到路线与 iClass 业务会话，并通过响应头 `Date` 校准服务器时钟偏差。
    ///
    /// # Errors
    ///
    /// 路线不可用、主会话需重新认证或 iClass 业务会话建立失败时返回带路线信息的错误。
    pub async fn signin_warmup(&mut self) -> RoutedResult<SigninWarmupResult> {
        let resolution = self.resolve_operation(Operation::Feature(ReadonlyFeature::Signin))?;
        let (resolution, result) = crate::facade::routing::read_with_fallback!(
            self,
            resolution,
            crate::features::signin::warmup_signin(self.runtime_for(resolution.mode)).await
        );
        self.finish_routed(resolution, result)
    }

    /// 获取不阻塞业务锁的签到遥测观察器。
    #[must_use]
    pub fn signin_telemetry_observer(&self) -> SigninTelemetryObserver {
        SigninTelemetryObserver {
            direct: self.direct_runtime.feature_state(),
            webvpn: self.webvpn_runtime.feature_state(),
        }
    }

    /// 读取最近一次由 iClass HTTP `Date` 响应头校准得到的时钟偏差（`server_ms - local_ms`）。
    #[must_use]
    pub fn signin_clock_offset_ms(&self) -> Option<i64> {
        self.signin_telemetry_observer().clock_offset_ms()
    }

    /// 读取当前正在执行的课堂签到超时重试序号（未在重试时为 `0`）。
    #[must_use]
    pub fn signin_retry_attempt(&self) -> u32 {
        self.signin_telemetry_observer().retry_attempt()
    }

    /// 导出当前进程内存中保留的脱敏课堂签到诊断记录。
    #[must_use]
    pub fn signin_diagnostics(&self) -> Vec<SigninDiagnosticEntry> {
        self.signin_telemetry_observer().diagnostics()
    }

    /// 通过签到功能路由获取课堂签到二维码内容，不提交签到。
    ///
    /// # Errors
    /// 课程安排标识、时间偏移、路线、会话或上游响应无效时返回错误。
    pub async fn signin_qr(&mut self, course_id: &str, offset_ms: u32) -> RoutedResult<SigninQr> {
        let resolution = self.resolve_operation(Operation::Feature(ReadonlyFeature::Signin))?;
        let (resolution, result) = crate::facade::routing::read_with_fallback!(
            self,
            resolution,
            crate::features::signin::get_qr(
                self.runtime_for(resolution.mode),
                course_id,
                offset_ms
            )
            .await
        );
        self.finish_routed(resolution, result)
    }

    /// 通过 SPOC 路线策略读取当前作业列表。
    ///
    /// # Errors
    ///
    /// 路线解析、会话校验、上游请求或响应解析失败时返回错误。
    pub async fn spoc_assignments(&mut self) -> RoutedResult<SpocAssignments> {
        let resolution = self.resolve_operation(Operation::Feature(ReadonlyFeature::Spoc))?;
        let (resolution, result) = crate::facade::routing::read_with_fallback!(
            self,
            resolution,
            crate::features::spoc::get_assignments(self.runtime_for(resolution.mode)).await
        );
        self.finish_routed(resolution, result)
    }

    /// 读取当前 SPOC 列表，并返回安全的全局页面完成证据。
    ///
    /// # Errors
    ///
    /// 路线解析、会话校验、上游请求或响应解析失败时返回错误。
    pub async fn spoc_assignments_diagnostics(
        &mut self,
    ) -> RoutedResult<SpocAssignmentsDiagnostics> {
        let resolution = self.resolve_operation(Operation::Feature(ReadonlyFeature::Spoc))?;
        let (resolution, result) = crate::facade::routing::read_with_fallback!(
            self,
            resolution,
            crate::features::spoc::get_assignments_diagnostics(self.runtime_for(resolution.mode))
                .await
        );
        self.finish_routed(resolution, result)
    }

    /// 通过 SPOC 路线策略读取一项作业详情。
    ///
    /// # Errors
    ///
    /// 路线解析、会话校验、上游请求或响应解析失败时返回错误。
    pub async fn spoc_assignment(
        &mut self,
        assignment_id: &str,
    ) -> RoutedResult<SpocAssignmentDetail> {
        let resolution = self.resolve_operation(Operation::Feature(ReadonlyFeature::Spoc))?;
        let (resolution, result) = crate::facade::routing::read_with_fallback!(
            self,
            resolution,
            crate::features::spoc::get_assignment_detail(
                self.runtime_for(resolution.mode),
                assignment_id,
            )
            .await
        );
        self.finish_routed(resolution, result)
    }

    /// 通过希冀路线策略读取作业。
    ///
    /// # Errors
    ///
    /// 路线解析、会话校验、上游请求或响应解析失败时返回错误。
    pub async fn judge_assignments(
        &mut self,
        include_expired: bool,
    ) -> RoutedResult<Vec<JudgeAssignmentSummary>> {
        let resolution = self.resolve_operation(Operation::Feature(ReadonlyFeature::Judge))?;
        let (resolution, result) = crate::facade::routing::read_with_fallback!(
            self,
            resolution,
            crate::features::judge::get_assignments(
                self.runtime_for(resolution.mode),
                include_expired,
            )
            .await
        );
        self.finish_routed(resolution, result)
    }

    /// 通过希冀路线策略读取作业，并返回安全解析计数。
    ///
    /// # Errors
    ///
    /// 路线解析、会话校验、上游请求或响应解析失败时返回错误。
    pub async fn judge_assignments_diagnostics(
        &mut self,
        include_expired: bool,
    ) -> RoutedResult<JudgeAssignmentsDiagnostics> {
        let resolution = self.resolve_operation(Operation::Feature(ReadonlyFeature::Judge))?;
        let (resolution, result) = crate::facade::routing::read_with_fallback!(
            self,
            resolution,
            crate::features::judge::get_assignments_diagnostics(
                self.runtime_for(resolution.mode),
                include_expired,
            )
            .await
        );
        self.finish_routed(resolution, result)
    }

    /// 通过希冀路线策略读取一项作业详情。
    ///
    /// # Errors
    ///
    /// 路线解析、会话校验、上游请求或响应解析失败时返回错误。
    pub async fn judge_assignment(
        &mut self,
        course_id: &str,
        assignment_id: &str,
    ) -> RoutedResult<JudgeAssignmentDetail> {
        let resolution = self.resolve_operation(Operation::Feature(ReadonlyFeature::Judge))?;
        let (resolution, result) = crate::facade::routing::read_with_fallback!(
            self,
            resolution,
            crate::features::judge::get_assignment_detail(
                self.runtime_for(resolution.mode),
                course_id,
                assignment_id,
            )
            .await
        );
        self.finish_routed(resolution, result)
    }

    /// 通过一次希冀路线策略决策读取多项作业详情。
    ///
    /// # Errors
    ///
    /// 路线解析、会话校验、上游请求或响应解析失败时返回错误。
    pub async fn judge_assignment_details(
        &mut self,
        keys: &[JudgeAssignmentKey],
    ) -> RoutedResult<Vec<JudgeAssignmentDetail>> {
        let resolution = self.resolve_operation(Operation::Feature(ReadonlyFeature::Judge))?;
        let (resolution, result) = crate::facade::routing::read_with_fallback!(
            self,
            resolution,
            crate::features::judge::get_assignment_details(self.runtime_for(resolution.mode), keys)
                .await
        );
        self.finish_routed(resolution, result)
    }
}
