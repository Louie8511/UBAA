import 'package:flutter/foundation.dart' show visibleForTesting;
import 'package:flutter/services.dart';

/// 预约签到期间的屏幕常亮控制通道（零第三方依赖）。
final class SigninWakelock {
  const SigninWakelock._();

  static const MethodChannel _channel = MethodChannel(
    'cn.edu.buaa.ubaa/wakelock',
  );

  @visibleForTesting
  static Future<bool> Function(bool enabled)? debugOverride;

  /// 请求开启或关闭屏幕常亮；平台不支持或测试环境未挂载时安全返回 `false`。
  static Future<bool> setEnabled(bool enabled) async {
    final override = debugOverride;
    if (override != null) return override(enabled);
    try {
      final result = await _channel.invokeMethod<bool>('setEnabled', <String, Object>{
        'enabled': enabled,
      });
      return result ?? false;
    } on MissingPluginException {
      return false;
    } on PlatformException {
      return false;
    }
  }
}
