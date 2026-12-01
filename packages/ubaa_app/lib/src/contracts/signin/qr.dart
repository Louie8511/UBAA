import 'package:ubaa_domain/ubaa_domain.dart';

/// 课堂签到二维码内容及写入二维码的毫秒时间戳。
final class SigninQr {
  const SigninQr({required this.content, required this.timestamp});

  final String content;
  final int timestamp;
}

abstract interface class SigninQrBackend {
  Future<SigninQr> fetchSigninQr(String courseId, Duration offset);
}

/// 课堂签到会话预热、服务端时钟偏差与脱敏诊断读取能力。
abstract interface class SigninWarmupBackend {
  Future<FeatureResult> warmupSignin();
  Duration? get signinClockOffset;
  int get signinActiveRetryAttempt;
  String exportSigninDiagnostics();
}
