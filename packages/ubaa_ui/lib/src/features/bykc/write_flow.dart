import 'package:flutter/material.dart';
import 'package:ubaa_domain/ubaa_domain.dart';
import '../../common/read_navigator.dart' show FeatureReadNavigatorState;
import '../../shared/dialogs/confirmation.dart';
import '../../shared/feedback.dart';
import '../../write_callbacks.dart';

/// 博雅选课/退选的一次点击提交流程，保持一次性意图与列表刷新边界。
Future<void> runBykcCourseWriteFlow({
  required BuildContext context,
  required WriteOperation operation,
  required int courseId,
  required WritePreparationRunner run,
  required Future<WriteIntent> Function(WriteOperation, int) prepare,
  required WriteConfirmationRunner confirm,
  required Future<void> Function() cancel,
  required WriteState Function() state,
  required bool Function() isBusy,
  required bool Function() isCurrent,
  required bool Function() isMounted,
  required void Function((WriteOperation, int)?) setActive,
  required FeatureReadNavigatorState? page,
}) async {
  if (operation == WriteOperation.bykcDeselectCourse &&
      !await uiConfirmIrreversible(
        context,
        title: '退选这门课程？',
        message: '退选后名额可能被他人选走，无法保证再次选上。',
        action: '确认退选',
        danger: true,
      )) {
    return;
  }
  if (!isCurrent() || isBusy()) return;
  var attempted = false;
  WriteOutcome? outcome;
  String? failure;
  Object? failureDetails;
  WriteIntent? intent;
  setActive((operation, courseId));
  page?.beginBykcCourseWrite();
  try {
    intent = await run(
      () => prepare(operation, courseId),
      expectedOperation: operation,
    );
    if (!isCurrent() || intent == null) return;
    attempted = true;
    outcome = await confirm();
  } on Object catch (error) {
    if (isMounted() && isCurrent()) {
      failure = attempted ? '结果未确认，请刷新后查看，勿重复提交' : '提交失败，请刷新后重试';
      failureDetails = error;
    }
  } finally {
    if (isCurrent() &&
        intent != null &&
        (outcome == null || state().intent?.intentId == intent.intentId) &&
        !state().isSubmitting) {
      await cancel();
    }
    try {
      if (isCurrent()) {
        final refreshed = await page?.finishBykcCourseWrite(refresh: attempted);
        if (isCurrent()) {
          if (failure != null) {
            UbaaFeedback.showWarning(context, failure, failureDetails);
          } else if (outcome != null) {
            final success =
                outcome.result?.success == true &&
                outcome.result?.outcomeUnknown != true;
            final label = operation == WriteOperation.bykcSelectCourse
                ? '选课'
                : '退选';
            UbaaFeedback.show(
              context,
              success
                  ? (refreshed == true ? '$label成功' : '$label成功，列表暂未更新')
                  : outcome.message,
              error: outcome.error ?? outcome.resultError,
              kind: success && refreshed == true
                  ? UbaaFeedbackKind.success
                  : UbaaFeedbackKind.warning,
            );
          }
        }
      }
    } on Object {
      if (isMounted() && isCurrent()) {
        UbaaFeedback.show(
          context,
          '列表暂未更新，请刷新后查看',
          kind: UbaaFeedbackKind.warning,
        );
      }
    } finally {
      if (isMounted()) setActive(null);
    }
  }
}
