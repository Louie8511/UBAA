import 'dart:async';
import 'dart:math' show max;
import 'package:flutter/foundation.dart' show visibleForTesting;
import 'package:flutter/material.dart';
import 'package:ubaa_domain/ubaa_domain.dart';
import '../../shared/when.dart'
    show uiCampusNow, uiDirectSigninOpensAt, uiParseCampusTime;
import '../../theme.dart' show UbaaTheme;
import '../../write_callbacks.dart';

/// 会话预热提前量：课前 4 分 30 秒。
@visibleForTesting
const signinWarmupLead = Duration(minutes: 4, seconds: 30);

/// 准备阶段网络超时的最大重试次数与退避间隔。
const _maxPrepareTimeoutRetries = 3;
const _prepareRetryBackoff = Duration(milliseconds: 2500);

/// 预约签到的实时阶段。
@visibleForTesting
enum SigninReservationStage {
  waiting,
  warmingUp,
  submitting,
  retrying,
  signed,
  failed,
}

/// 单门课程的预约签到状态快照。
@visibleForTesting
final class SigninReservationEntry {
  SigninReservationEntry({
    required this.scheduleId,
    required this.action,
    required this.beginTime,
    required this.endTime,
  });

  final String scheduleId;
  SigninPerformAction action;
  String beginTime;
  String endTime;
  SigninReservationStage stage = SigninReservationStage.waiting;
  bool warmupAttempted = false;
  bool submitStarted = false;
  bool cancelled = false;
  int localRetry = 0;
  String? failureReason;

  bool get isActive => switch (stage) {
    SigninReservationStage.waiting ||
    SigninReservationStage.warmingUp ||
    SigninReservationStage.submitting ||
    SigninReservationStage.retrying => !cancelled,
    SigninReservationStage.signed || SigninReservationStage.failed => false,
  };

  bool get canCancel => switch (stage) {
    SigninReservationStage.waiting ||
    SigninReservationStage.warmingUp ||
    SigninReservationStage.retrying => !cancelled,
    SigninReservationStage.submitting ||
    SigninReservationStage.signed ||
    SigninReservationStage.failed => false,
  };
}

/// 格式化预约签到剩余倒计时（`mm:ss` 或 `HH:mm:ss`）。
@visibleForTesting
String formatSigninCountdown(Duration remaining) {
  final totalSeconds = remaining.isNegative ? 0 : (remaining.inMilliseconds + 999) ~/ 1000;
  final hours = totalSeconds ~/ 3600;
  final minutes = (totalSeconds % 3600) ~/ 60;
  final seconds = totalSeconds % 60;
  String two(int v) => v.toString().padLeft(2, '0');
  return hours > 0
      ? '${two(hours)}:${two(minutes)}:${two(seconds)}'
      : '${two(minutes)}:${two(seconds)}';
}

/// 计算校准后的当前校园时间。
DateTime calibratedSigninNow(SigninScheduleAccess? schedule) {
  final offset = schedule?.clockOffset?.call() ?? Duration.zero;
  return uiCampusNow().add(offset);
}

/// 预约开启期间顶部的常亮与保持前台提示横幅。
class SigninKeepAwakeBanner extends StatelessWidget {
  const SigninKeepAwakeBanner({required this.wakelockEnabled, super.key});

  final bool wakelockEnabled;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;
    final text = wakelockEnabled
        ? '已开启屏幕常亮防休眠，请保持应用在前台、勿锁屏或切后台'
        : '预约签到进行中：请保持屏幕常亮并停留在前台，勿锁屏或切后台';
    return Container(
      margin: const EdgeInsets.only(bottom: 8),
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
      decoration: BoxDecoration(
        color: scheme.secondaryContainer.withValues(alpha: 0.65),
        borderRadius: BorderRadius.circular(UbaaTheme.cardRadius),
        border: Border.all(color: scheme.outlineVariant),
      ),
      child: Row(
        children: [
          Icon(
            Icons.wb_sunny_outlined,
            size: 18,
            color: scheme.onSecondaryContainer,
          ),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              text,
              style: theme.textTheme.bodySmall?.copyWith(
                color: scheme.onSecondaryContainer,
                fontWeight: FontWeight.w500,
              ),
            ),
          ),
        ],
      ),
    );
  }
}

/// 课程卡片底部的预约状态与手动取消栏。
class SigninReservationStatusBar extends StatelessWidget {
  const SigninReservationStatusBar({
    required this.entry,
    required this.now,
    required this.coreRetryAttempt,
    required this.onCancel,
    super.key,
  });

  final SigninReservationEntry entry;
  final DateTime now;
  final int coreRetryAttempt;
  final VoidCallback? onCancel;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;
    final begin = uiParseCampusTime(entry.beginTime, day: now);
    final submitAt = begin == null ? null : uiDirectSigninOpensAt(begin);
    final remaining = submitAt == null ? Duration.zero : submitAt.difference(now);
    final retry = max(entry.localRetry, coreRetryAttempt);

    final (IconData icon, Color color, String text) = switch (entry.stage) {
      SigninReservationStage.waiting => (
        Icons.schedule_rounded,
        scheme.primary,
        '等待开窗 · 倒计时 ${formatSigninCountdown(remaining)}',
      ),
      SigninReservationStage.warmingUp => (
        Icons.sync_rounded,
        scheme.primary,
        '预热会话中 · 倒计时 ${formatSigninCountdown(remaining)}',
      ),
      SigninReservationStage.submitting => (
        Icons.cloud_upload_outlined,
        scheme.primary,
        retry > 0 ? '第 $retry 次重试' : '正在提交',
      ),
      SigninReservationStage.retrying => (
        Icons.refresh_rounded,
        UbaaTheme.warning(scheme),
        '第 ${max(1, retry)} 次重试',
      ),
      SigninReservationStage.signed => (
        Icons.check_circle_outline_rounded,
        scheme.primary,
        '已签到',
      ),
      SigninReservationStage.failed => (
        Icons.error_outline_rounded,
        scheme.error,
        entry.failureReason ?? '签到未完成',
      ),
    };

    return Padding(
      padding: const EdgeInsets.only(top: 10),
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
        decoration: BoxDecoration(
          color: scheme.surfaceContainerHighest.withValues(alpha: 0.45),
          borderRadius: BorderRadius.circular(10),
        ),
        child: Row(
          children: [
            Icon(icon, size: 16, color: color),
            const SizedBox(width: 6),
            Expanded(
              child: Text(
                text,
                style: theme.textTheme.bodySmall?.copyWith(
                  color: color,
                  fontWeight: FontWeight.w500,
                ),
              ),
            ),
            if (entry.canCancel && onCancel != null) ...[
              const SizedBox(width: 8),
              TextButton(
                style: TextButton.styleFrom(
                  visualDensity: VisualDensity.compact,
                  padding: const EdgeInsets.symmetric(horizontal: 8),
                  minimumSize: const Size(0, 28),
                  tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                ),
                onPressed: onCancel,
                child: const Text('取消预约'),
              ),
            ],
          ],
        ),
      ),
    );
  }
}

/// 执行单门预约课程的自动提交流程（含准备阶段超时重试、业务拒绝即停与未知结果复查）。
Future<void> executeScheduledSignin({
  required SigninReservationEntry entry,
  required SigninScheduleAccess? schedule,
  required SigninStarter? fallbackStarter,
  required SigninStatusChecker? statusChecker,
  required bool Function() isAlive,
  required VoidCallback onStateChanged,
}) async {
  var attempt = 0;
  while (isAlive() && !entry.cancelled) {
    entry.localRetry = attempt;
    entry.stage = attempt > 0
        ? SigninReservationStage.retrying
        : SigninReservationStage.submitting;
    onStateChanged();

    try {
      if (schedule?.perform case final perform?) {
        final outcome = await perform(entry.action);
        if (!isAlive() || entry.cancelled) return;
        if (outcome == null) {
          entry.stage = SigninReservationStage.failed;
          entry.failureReason = '当前有其他操作进行中，自动提交已停止';
          onStateChanged();
          return;
        }
        if (outcome.result?.success == true &&
            outcome.result?.outcomeUnknown != true) {
          entry.stage = SigninReservationStage.signed;
          entry.failureReason = null;
          onStateChanged();
          return;
        }
        final unknown =
            outcome.result?.outcomeUnknown == true ||
            outcome.error?.code == UbaaErrorCode.outcomeUnknown;
        if (unknown && statusChecker != null) {
          try {
            if (await statusChecker(entry.scheduleId)) {
              if (!isAlive() || entry.cancelled) return;
              entry.stage = SigninReservationStage.signed;
              entry.failureReason = null;
              onStateChanged();
              return;
            }
          } on Object {
            // 复查失败保留原始结果未知提示，不重放写入。
          }
        }
        entry.stage = SigninReservationStage.failed;
        entry.failureReason = outcome.message.trim().isNotEmpty
            ? outcome.message
            : (outcome.resultError?.message ??
                  outcome.error?.message ??
                  '签到未完成');
        onStateChanged();
        return;
      }

      if (fallbackStarter != null) {
        await fallbackStarter(entry.action);
        if (!isAlive() || entry.cancelled) return;
        final signed = statusChecker != null
            ? await statusChecker(entry.scheduleId)
            : true;
        entry.stage = signed
            ? SigninReservationStage.signed
            : SigninReservationStage.failed;
        if (!signed) entry.failureReason = '签到未完成，请手动核对状态';
        onStateChanged();
        return;
      }

      entry.stage = SigninReservationStage.failed;
      entry.failureReason = '当前状态暂不支持自动提交';
      onStateChanged();
      return;
    } on UiError catch (error) {
      if (!isAlive() || entry.cancelled) return;
      if (error.code == UbaaErrorCode.businessRejected) {
        entry.stage = SigninReservationStage.failed;
        entry.failureReason = error.message;
        onStateChanged();
        return;
      }
      if (error.code == UbaaErrorCode.timeout &&
          attempt < _maxPrepareTimeoutRetries) {
        attempt++;
        entry.localRetry = attempt;
        entry.stage = SigninReservationStage.retrying;
        onStateChanged();
        await Future<void>.delayed(_prepareRetryBackoff);
        if (!isAlive() || entry.cancelled) return;
        if (statusChecker != null) {
          try {
            if (await statusChecker(entry.scheduleId)) {
              entry.stage = SigninReservationStage.signed;
              entry.failureReason = null;
              onStateChanged();
              return;
            }
          } on Object {
            // 继续进入下一次准备尝试。
          }
        }
        continue;
      }
      entry.stage = SigninReservationStage.failed;
      entry.failureReason = error.message;
      onStateChanged();
      return;
    } on Object {
      if (!isAlive() || entry.cancelled) return;
      entry.stage = SigninReservationStage.failed;
      entry.failureReason = '提交失败，请刷新后重试';
      onStateChanged();
      return;
    }
  }
}
