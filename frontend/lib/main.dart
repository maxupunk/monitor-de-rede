import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_web_plugins/url_strategy.dart';
import 'package:intl/date_symbol_data_local.dart';
import 'package:netmonitor_app/app/app.dart';
import 'package:netmonitor_app/app/session_scoped_providers.dart';
import 'package:netmonitor_app/core/utils/provider_retry.dart';

Future<void> main() async {
  WidgetsFlutterBinding.ensureInitialized();
  usePathUrlStrategy();
  await initializeDateFormatting('pt_BR');
  final sessionProviders = SessionScopedProviders();
  runApp(
    ProviderScope(
      retry: noProviderRetry,
      observers: <ProviderObserver>[sessionProviders],
      child: NetMonitorApp(sessionProviders: sessionProviders),
    ),
  );
}
