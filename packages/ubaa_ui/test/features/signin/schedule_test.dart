import 'dart:async';
import 'package:clock/clock.dart';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ubaa_domain/ubaa_domain.dart';
import 'package:ubaa_ui/src/features/coursework/course_participation.dart';
import 'package:ubaa_ui/ubaa_ui.dart';

void main() {
  tearDown(() {
    SigninWakelock.debugOverride = null;
  });

  testWidgets('课前 10 分钟及更早显示预约签到按钮且在开窗后保留手动上课入口', (tester) async {
    for (final (hour, minute, expectReserve, expectManual) in [
      (7, 45, true, false),
      (7, 50, true, false),
      (7, 56, false, true),
    ]) {
      await withClock(
        Clock.fixed(DateTime.utc(2026, 10, 28, hour - 8, minute)),
        () async {
          await tester.pumpWidget(
            _buildSigninHarness(
              onSignin: (_) async {},
              schedule: SigninScheduleAccess(
                perform: (_) async => const WriteOutcome(
                  operation: WriteOperation.signinPerform,
                  message: '每日课程已提交',
                  result: WriteCommitResult(
                    operation: WriteOperation.signinPerform,
                    success: true,
                    message: '上课成功',
                    outcomeUnknown: false,
                  ),
                ),
              ),
            ),
          );
          expect(
            find.widgetWithText(OutlinedButton, '预约签到'),
            expectReserve ? findsOneWidget : findsNothing,
            reason: '$hour:$minute reserve',
          );
          expect(
            find.widgetWithText(FilledButton, '上课'),
            expectManual ? findsOneWidget : findsNothing,
            reason: '$hour:$minute manual',
          );
          await tester.pumpWidget(const SizedBox.shrink());
        },
      );
    }
  });

  testWidgets('预约签到开启屏幕常亮并按校准时钟执行 4m30s 预热与 4m00s 自动提交', (tester) async {
    final wakelockCalls = <bool>[];
    SigninWakelock.debugOverride = (enabled) async {
      wakelockCalls.add(enabled);
      return true;
    };

    // 本机时间固定在 07:50:00，服务端时钟快 +3m00s（校准后为 07:53:00）。
    var clockOffset = const Duration(minutes: 3);
    final warmupCompleter = Completer<bool>();
    final warmupCalls = <String>[];
    final submitCalls = <String>[];

    await withClock(
      Clock.fixed(DateTime.utc(2026, 10, 27, 23, 50)),
      () async {
        // DateTime.utc(2026, 10, 27, 23, 50) == 北京时间 2026-10-28 07:50:00
        await tester.pumpWidget(
          _buildSigninHarness(
            schedule: SigninScheduleAccess(
              clockOffset: () => clockOffset,
              warmup: (courseId) {
                warmupCalls.add(courseId);
                return warmupCompleter.future;
              },
              perform: (action) async {
                submitCalls.add(action.scheduleId);
                return const WriteOutcome(
                  operation: WriteOperation.signinPerform,
                  message: '每日课程已提交',
                  result: WriteCommitResult(
                    operation: WriteOperation.signinPerform,
                    success: true,
                    message: '上课成功',
                    outcomeUnknown: false,
                  ),
                );
              },
            ),
          ),
        );

        await tester.tap(find.widgetWithText(OutlinedButton, '预约签到'));
        await tester.pump();

        expect(wakelockCalls, [true]);
        expect(find.textContaining('已开启屏幕常亮防休眠'), findsOneWidget);
        expect(find.textContaining('等待开窗 · 倒计时 03:00'), findsOneWidget);
        expect(find.widgetWithText(TextButton, '取消预约'), findsOneWidget);
        expect(warmupCalls, isEmpty);

        // 服务端偏差推进至 +5m30s（校准时间 07:55:30 = 课前 4 分 30 秒） -> 触发预热。
        clockOffset = const Duration(minutes: 5, seconds: 30);
        await tester.pump(const Duration(seconds: 1));
        expect(warmupCalls, ['sched-1']);
        expect(find.textContaining('预热会话中'), findsOneWidget);

        warmupCompleter.complete(false);
        await tester.pump();
        expect(submitCalls, isEmpty);

        // 服务端偏差推进至 +6m00s（校准时间 07:56:00 = 课前 4 分钟） -> 自动提交。
        clockOffset = const Duration(minutes: 6);
        await tester.pump(const Duration(seconds: 1));
        await tester.pump();

        expect(submitCalls, ['sched-1']);
        expect(find.text('已签到'), findsOneWidget);
        expect(wakelockCalls, [true, false]);
        await tester.pumpWidget(const SizedBox.shrink());
      },
    );
  });

  testWidgets('支持随时手动取消预约并释放常亮，业务拒绝透传原始原因且停止重试', (tester) async {
    final wakelockCalls = <bool>[];
    SigninWakelock.debugOverride = (enabled) async {
      wakelockCalls.add(enabled);
      return true;
    };

    var clockOffset = Duration.zero;
    var submitAttempts = 0;

    await withClock(
      Clock.fixed(DateTime.utc(2026, 10, 27, 23, 50)),
      () async {
        await tester.pumpWidget(
          _buildSigninHarness(
            schedule: SigninScheduleAccess(
              clockOffset: () => clockOffset,
              perform: (_) async {
                submitAttempts++;
                return const WriteOutcome(
                  operation: WriteOperation.signinPerform,
                  message: '上课失败：设备或位置参数不满足签到要求',
                  result: WriteCommitResult(
                    operation: WriteOperation.signinPerform,
                    success: false,
                    message: '上课失败：设备或位置参数不满足签到要求',
                    outcomeUnknown: false,
                  ),
                  resultError: UiError(
                    code: UbaaErrorCode.businessRejected,
                    title: '签到失败',
                    message: '学校服务未接受本次操作',
                  ),
                );
              },
            ),
          ),
        );

        // 先预约再手动取消。
        await tester.tap(find.widgetWithText(OutlinedButton, '预约签到'));
        await tester.pump();
        expect(wakelockCalls, [true]);

        await tester.tap(find.widgetWithText(TextButton, '取消预约'));
        await tester.pump();
        expect(wakelockCalls, [true, false]);
        expect(find.textContaining('等待开窗'), findsNothing);

        // 重新预约并推进到开窗，验证业务拒绝立即停止且展示服务端原始原因。
        await tester.tap(find.widgetWithText(OutlinedButton, '预约签到'));
        await tester.pump();
        clockOffset = const Duration(minutes: 6);
        await tester.pump(const Duration(seconds: 1));
        await tester.pump();

        expect(submitAttempts, 1);
        expect(find.text('上课失败：设备或位置参数不满足签到要求'), findsOneWidget);
        expect(wakelockCalls.last, isFalse);
        await tester.pumpWidget(const SizedBox.shrink());
      },
    );
  });

  testWidgets('实时展示第 N 次重试并在结果未知但复查已签到时显示已签到', (tester) async {
    SigninWakelock.debugOverride = (_) async => true;
    var clockOffset = Duration.zero;
    var retryAttempt = 2;
    final submitCompleter = Completer<WriteOutcome?>();

    await withClock(
      Clock.fixed(DateTime.utc(2026, 10, 27, 23, 55)),
      () async {
        await tester.pumpWidget(
          _buildSigninHarness(
            onCheckStatus: (_) async => true,
            schedule: SigninScheduleAccess(
              clockOffset: () => clockOffset,
              retryAttempt: () => retryAttempt,
              perform: (_) => submitCompleter.future,
            ),
          ),
        );

        await tester.tap(find.widgetWithText(OutlinedButton, '预约签到'));
        await tester.pump();
        clockOffset = const Duration(minutes: 1);
        await tester.pump(const Duration(seconds: 1));
        expect(find.text('第 2 次重试'), findsOneWidget);

        retryAttempt = 0;
        submitCompleter.complete(
          const WriteOutcome(
            operation: WriteOperation.signinPerform,
            message: '结果未确认，请刷新后查看，勿重复提交',
            result: WriteCommitResult(
              operation: WriteOperation.signinPerform,
              success: false,
              message: '结果未确认，请刷新后查看，勿重复提交',
              outcomeUnknown: true,
            ),
          ),
        );
        await tester.pump();
        await tester.pump();

        expect(find.text('已签到'), findsOneWidget);
        await tester.pumpWidget(const SizedBox.shrink());
      },
    );
  });
}

Widget _buildSigninHarness({
  SigninStarter? onSignin,
  SigninScheduleAccess? schedule,
  SigninStatusChecker? onCheckStatus,
}) => MaterialApp(
  theme: UbaaTheme.light(),
  home: Scaffold(
    body: CourseParticipationContent(
      feature: FeatureId.signin,
      onSignin: onSignin,
      signinSchedule: schedule,
      onCheckSigninStatus: onCheckStatus,
      evaluationRow: (_) => const SizedBox.shrink(),
      details: const [
        FeatureDetail(
          title: '软件工程',
          presentation: SigninPresentation(
            courseId: 'course-1',
            actionTarget: 'sched-1',
            classBeginTime: '08:00',
            classEndTime: '09:40',
            signStatus: 0,
          ),
          actions: [
            SigninPerformAction(
              scheduleId: 'sched-1',
              eligibility: ActionEligibility.allowed,
            ),
          ],
        ),
      ],
    ),
  ),
);
