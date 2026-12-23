import 'package:cupertino_ui/cupertino_ui.dart'
    show GlobalCupertinoLocalizations;
import 'package:flutter_localizations/flutter_localizations.dart'
    show GlobalWidgetsLocalizations;
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/app/router.dart';
import 'package:netmonitor_app/app/session_scoped_providers.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/config/server_config.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/utils/theme_preference.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Aplicação raiz NetMonitor (Material Design 3, pt-BR primário + en fallback).
class NetMonitorApp extends ConsumerStatefulWidget {
  const NetMonitorApp({super.key, this.sessionProviders});

  /// Esvazia o estado das telas quando outra sessão começa.
  final SessionScopedProviders? sessionProviders;

  @override
  ConsumerState<NetMonitorApp> createState() => _NetMonitorAppState();
}

class _NetMonitorAppState extends ConsumerState<NetMonitorApp> {
  bool _bootstrapped = false;
  bool _hadSession = false;

  @override
  void initState() {
    super.initState();
    Future<void>.microtask(_bootstrap);
  }

  Future<void> _bootstrap() async {
    await ref.read(serverConfigProvider.notifier).initialize();
    await ref.read(authProvider.notifier).initialize();
    if (mounted) {
      setState(() => _bootstrapped = true);
    }
  }

  /// No começo da sessão nova, e não no fim da anterior: aí nenhuma tela está
  /// montada para ver o estado sumir debaixo dela.
  void _onSessionChanged(String? previous, String? next) {
    final starting =
        (previous == null || previous.isEmpty) &&
        next != null &&
        next.isNotEmpty;
    if (!starting) return;
    if (_hadSession) {
      widget.sessionProviders?.reset(
        ProviderScope.containerOf(context, listen: false),
      );
    }
    _hadSession = true;
  }

  @override
  Widget build(BuildContext context) {
    ref.listen<String?>(sessionTokenProvider, _onSessionChanged);
    final themeMode = ref.watch(themePreferenceProvider);

    if (!_bootstrapped) {
      return BootstrapSplashApp(themeMode: themeMode);
    }

    final router = ref.watch(appRouterProvider);

    return MaterialApp.router(
      title: 'NetMonitor',
      debugShowCheckedModeBanner: false,
      theme: AppTheme.light(),
      darkTheme: AppTheme.dark(),
      themeMode: themeMode,
      routerConfig: router,
      locale: const Locale('pt', 'BR'),
      supportedLocales: const <Locale>[Locale('pt', 'BR'), Locale('en')],
      localizationsDelegates: const <LocalizationsDelegate<dynamic>>[
        GlobalMaterialLocalizations.delegate,
        GlobalWidgetsLocalizations.delegate,
        GlobalCupertinoLocalizations.delegate,
      ],
    );
  }
}

/// Tela de espera enquanto a sessão e o servidor são restaurados.
///
/// Usa só `builder`, sem `home`: um `MaterialApp` com `home` cria um
/// `Navigator` que anuncia `/` ao navegador e apaga o endereço pedido
/// (`/deploys/github?code=…`, um link direto) antes de o `GoRouter` lê-lo.
class BootstrapSplashApp extends StatelessWidget {
  const BootstrapSplashApp({super.key, required this.themeMode});

  final ThemeMode themeMode;

  @override
  Widget build(BuildContext context) {
    return MaterialApp(
      title: 'NetMonitor',
      debugShowCheckedModeBanner: false,
      theme: AppTheme.light(),
      darkTheme: AppTheme.dark(),
      themeMode: themeMode,
      builder: (_, _) =>
          const Scaffold(body: Center(child: CircularProgressIndicator())),
    );
  }
}
