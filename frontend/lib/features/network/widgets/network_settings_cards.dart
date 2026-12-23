import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:netmonitor_app/core/areas/area_models.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/utils/device_presentation.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/network/models/diagnostics_models.dart';
import 'package:netmonitor_app/features/network/models/wifi_models.dart';
import 'package:netmonitor_app/features/network/providers/devices_provider.dart';
import 'package:netmonitor_app/features/network/providers/wifi_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

// ── 1. VendorRegistryCard (Settings -> Rede) ──────────────────────────────────

class VendorRegistryCard extends ConsumerStatefulWidget {
  const VendorRegistryCard({super.key});

  @override
  ConsumerState<VendorRegistryCard> createState() => _VendorRegistryCardState();
}

class _VendorRegistryCardState extends ConsumerState<VendorRegistryCard> {
  final _macCtrl = TextEditingController();
  MacVendorLookup? _lookupResult;
  bool _lookingUp = false;
  String? _lookupError;
  bool _refreshFailed = false;

  @override
  void initState() {
    super.initState();
    Future<void>.microtask(
      () => ref.read(vendorsProvider.notifier).fetchStatus(),
    );
  }

  @override
  void dispose() {
    _macCtrl.dispose();
    super.dispose();
  }

  Future<void> _refreshRegistry() async {
    final ok = await ref.read(vendorsProvider.notifier).refreshRegistry();
    if (mounted) setState(() => _refreshFailed = !ok);
  }

  Future<void> _testLookup() async {
    if (_lookingUp) return;
    final digits = _macCtrl.text.replaceAll(RegExp('[^0-9a-fA-F]'), '');
    if (digits.length < 6) {
      setState(() {
        _lookupResult = null;
        _lookupError = 'Informe pelo menos 6 dígitos do MAC.';
      });
      return;
    }
    setState(() {
      _lookingUp = true;
      _lookupError = null;
    });
    final res = await ref.read(vendorsProvider.notifier).lookup(_macCtrl.text);
    if (!mounted) return;
    setState(() {
      _lookupResult = res;
      _lookupError = res == null
          ? 'Não foi possível consultar este MAC agora. Tente de novo.'
          : null;
      _lookingUp = false;
    });
  }

  @override
  Widget build(BuildContext context) {
    final state = ref.watch(vendorsProvider);
    final status = state.status;
    final canWrite = ref.watch(authProvider).canWriteIn(ProductArea.network);

    return LayoutBuilder(
      builder: (context, constraints) {
        final isCompact = constraints.maxWidth < 520;
        final refreshButton = canWrite
            ? FilledButton.icon(
                onPressed: state.refreshing ? null : _refreshRegistry,
                icon: state.refreshing
                    ? const SizedBox(
                        width: 16,
                        height: 16,
                        child: CircularProgressIndicator(strokeWidth: 2),
                      )
                    : const Icon(Icons.sync, size: 18),
                label: Text(
                  state.refreshing ? 'Atualizando...' : 'Atualizar IEEE',
                ),
              )
            : null;

        return SectionCard(
          title: 'Base de Fabricantes (MAC OUI)',
          subtitle:
              'Identificação automática de fabricante e tipo de equipamento pelo MAC',
          icon: Icons.factory_outlined,
          trailing: isCompact ? null : refreshButton,
          footer: isCompact && refreshButton != null
              ? SymmetricalActionBar(children: <Widget>[refreshButton])
              : null,
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: <Widget>[
              if (state.error != null) ...<Widget>[
                InlineErrorPanel(
                  message: state.error!,
                  onRetry: _refreshFailed
                      ? _refreshRegistry
                      : () => ref.read(vendorsProvider.notifier).fetchStatus(),
                ),
                const SizedBox(height: 12),
              ],
              if (state.loading && status == null)
                const LoadingStateView(message: 'Consultando base OUI...')
              else if (status != null) ...<Widget>[
                Wrap(
                  spacing: 8,
                  runSpacing: 8,
                  children: <Widget>[
                    SemanticChip(
                      label: '${formatInteger(status.entries)} registros IEEE',
                      tone: SemanticTone.primary,
                    ),
                    SemanticChip(
                      label:
                          '${formatInteger(status.builtinEntries)} embutidos',
                      tone: SemanticTone.info,
                    ),
                    SemanticChip(
                      label: status.stale ? 'Desatualizada' : 'Atualizada',
                      tone: status.stale
                          ? SemanticTone.warning
                          : SemanticTone.success,
                    ),
                  ],
                ),
                const SizedBox(height: 10),
                KeyValueRow(
                  label: 'Última atualização',
                  value: formatDateTime(
                    status.updatedAt,
                    fallback: 'Nunca atualizada',
                  ),
                ),
                if (status.sources.isNotEmpty)
                  KeyValueRow(
                    label: 'Fontes',
                    value: status.sources.join(', '),
                  ),
              ],
              const SizedBox(height: 14),
              Row(
                children: <Widget>[
                  Expanded(
                    child: TextField(
                      controller: _macCtrl,
                      decoration: const InputDecoration(
                        labelText: 'Testar consulta de MAC',
                        hintText: 'DC:2C:6E:00:00:01',
                      ),
                    ),
                  ),
                  const SizedBox(width: 8),
                  FilledButton.tonalIcon(
                    onPressed: _lookingUp ? null : _testLookup,
                    icon: const Icon(Icons.search, size: 18),
                    label: const Text('Consultar'),
                  ),
                ],
              ),
              if (_lookupError != null) ...<Widget>[
                const SizedBox(height: 10),
                NestedPanel(
                  tone: SemanticTone.error,
                  child: Text(_lookupError!),
                ),
              ],
              if (_lookupResult != null) ...<Widget>[
                const SizedBox(height: 10),
                NestedPanel(
                  tone: _lookupResult!.vendor != null
                      ? SemanticTone.success
                      : SemanticTone.warning,
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: <Widget>[
                      Text(
                        _lookupResult!.vendor ?? 'Fabricante não encontrado',
                        style: context.textTheme.titleSmall?.copyWith(
                          fontWeight: FontWeight.w700,
                        ),
                      ),
                      if (_lookupResult!.organization != null)
                        Text(
                          _lookupResult!.organization!,
                          style: context.textTheme.bodySmall,
                        ),
                      if (_lookupResult!.locallyAdministered)
                        const Text(
                          'MAC aleatório / administrado localmente (privacidade).',
                        ),
                      if (_lookupResult!.hintDeviceType != null)
                        Text(
                          'Sugestão de tipo: ${deviceTypeLabel(_lookupResult!.hintDeviceType)}',
                        ),
                    ],
                  ),
                ),
              ],
            ],
          ),
        );
      },
    );
  }
}

// ── 2. WifiSettingsCard (Settings -> Wi-Fi) ───────────────────────────────────

class WifiSettingsCard extends ConsumerStatefulWidget {
  const WifiSettingsCard({super.key});

  @override
  ConsumerState<WifiSettingsCard> createState() => _WifiSettingsCardState();
}

class _WifiSettingsCardState extends ConsumerState<WifiSettingsCard> {
  final _liveCtrl = TextEditingController();
  final _bgCtrl = TextEditingController();
  final _retentionCtrl = TextEditingController();
  final _pingPongCountCtrl = TextEditingController();
  final _pingPongWindowCtrl = TextEditingController();
  Map<TextEditingController, String> _fieldErrors =
      const <TextEditingController, String>{};
  String _environment = 'office';
  bool _hydrated = false;

  @override
  void initState() {
    super.initState();
    Future<void>.microtask(_load);
  }

  Future<void> _load() async {
    await ref.read(wifiSettingsProvider.notifier).fetch();
    if (!mounted) return;
    _hydrate(ref.read(wifiSettingsProvider).settings);
  }

  void _hydrate(WifiSettingsModel? s) {
    if (s == null) return;
    setState(() {
      _liveCtrl.text = s.liveIntervalS.toString();
      _bgCtrl.text = s.backgroundIntervalS.toString();
      _retentionCtrl.text = s.roamingRetentionDays.toString();
      _pingPongCountCtrl.text = s.pingPongCount.toString();
      _pingPongWindowCtrl.text = s.pingPongWindowMin.toString();
      _environment = s.environment;
      _hydrated = true;
    });
  }

  @override
  void dispose() {
    _liveCtrl.dispose();
    _bgCtrl.dispose();
    _retentionCtrl.dispose();
    _pingPongCountCtrl.dispose();
    _pingPongWindowCtrl.dispose();
    super.dispose();
  }

  Future<void> _save() async {
    final current = ref.read(wifiSettingsProvider).settings;
    if (current == null) return;
    final errors = <TextEditingController, String>{};
    int read(TextEditingController ctrl, int min, int max) {
      final value = int.tryParse(ctrl.text.trim());
      if (value == null || value < min || value > max) {
        errors[ctrl] = 'Use de $min a $max.';
      }
      return value ?? min;
    }

    // Os limites do servidor (`network-wifi/src/settings.rs`).
    final model = WifiSettingsModel(
      liveIntervalS: read(_liveCtrl, 5, 300),
      backgroundIntervalS: read(_bgCtrl, 60, 900),
      environment: _environment,
      roamingRetentionDays: read(_retentionCtrl, 1, 365),
      pingPongCount: read(_pingPongCountCtrl, 2, 30),
      pingPongWindowMin: read(_pingPongWindowCtrl, 1, 120),
      apEnvironments: current.apEnvironments,
    );
    setState(() => _fieldErrors = errors);
    if (errors.isNotEmpty) return;
    final ok = await ref.read(wifiSettingsProvider.notifier).save(model);
    if (ok && mounted) {
      ScaffoldMessenger.of(context).showSnackBar(
        const SnackBar(content: Text('Configurações de Wi-Fi salvas.')),
      );
    }
  }

  @override
  Widget build(BuildContext context) {
    final state = ref.watch(wifiSettingsProvider);
    final canWrite = ref.watch(authProvider).canWriteIn(ProductArea.network);
    final router = GoRouter.maybeOf(context);
    final semantics = context.semanticColors;
    if (!_hydrated && state.settings != null) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted && !_hydrated) _hydrate(state.settings);
      });
    }

    return SectionCard(
      title: 'Preferências de Coleta e RF (Wi-Fi)',
      subtitle:
          'Cadência de leitura dos APs, ambiente de propagação RF e regras de roaming',
      icon: Icons.wifi,
      iconTone: SemanticTone.plugin,
      child: state.loading && state.settings == null
          ? const LoadingStateView(
              message: 'Carregando configurações de Wi-Fi...',
            )
          : state.settings == null && state.error != null
          ? InlineErrorPanel(message: state.error!, onRetry: _load)
          : Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: <Widget>[
                NestedPanel(
                  tone: SemanticTone.plugin,
                  child: LayoutBuilder(
                    builder: (context, constraints) {
                      final info = Column(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: <Widget>[
                          Text(
                            'Roteadores, APs e redes (SSIDs)',
                            style: context.textTheme.titleSmall?.copyWith(
                              fontWeight: FontWeight.w700,
                            ),
                          ),
                          const SizedBox(height: 2),
                          Text(
                            'Para adicionar roteadores Wi-Fi, ativar provedores ou editar redes sem fio, use a Central Wi-Fi.',
                            style: context.textTheme.bodySmall,
                          ),
                        ],
                      );
                      final openBtn = OutlinedButton.icon(
                        style: OutlinedButton.styleFrom(
                          foregroundColor: semantics.plugin,
                          side: BorderSide(color: semantics.plugin),
                        ),
                        onPressed: router != null
                            ? () => router.go('/wifi?tab=fleet')
                            : null,
                        icon: const Icon(Icons.router_outlined, size: 17),
                        label: const Text('Abrir Central Wi-Fi'),
                      );
                      if (constraints.maxWidth < 460) {
                        return Column(
                          crossAxisAlignment: CrossAxisAlignment.stretch,
                          children: <Widget>[
                            info,
                            const SizedBox(height: 10),
                            openBtn,
                          ],
                        );
                      }
                      return Row(
                        children: <Widget>[
                          Expanded(child: info),
                          const SizedBox(width: 12),
                          openBtn,
                        ],
                      );
                    },
                  ),
                ),
                const SizedBox(height: 14),
                if (state.error != null) ...<Widget>[
                  NestedPanel(
                    tone: SemanticTone.error,
                    child: Text(state.error!),
                  ),
                  const SizedBox(height: 12),
                ],
                ResponsiveFieldRow(
                  breakpoint: 480,
                  children: <Widget>[
                    TextField(
                      controller: _liveCtrl,
                      enabled: canWrite,
                      keyboardType: TextInputType.number,
                      decoration: InputDecoration(
                        errorText: _fieldErrors[_liveCtrl],
                        labelText: 'Cadência ao vivo (s)',
                        helperText: 'Com o Mapa Wi-Fi aberto',
                      ),
                    ),
                    TextField(
                      controller: _bgCtrl,
                      enabled: canWrite,
                      keyboardType: TextInputType.number,
                      decoration: InputDecoration(
                        errorText: _fieldErrors[_bgCtrl],
                        labelText: 'Segundo plano (s)',
                        helperText: 'Sem mapa aberto (alertas e roaming)',
                      ),
                    ),
                  ],
                ),
                const SizedBox(height: 12),
                AppDropdownFormField<String>(
                  key: ValueKey<String>(_environment),
                  initialValue:
                      const <String>{
                        'open',
                        'office',
                        'walls',
                      }.contains(_environment)
                      ? _environment
                      : 'office',
                  decoration: const InputDecoration(
                    labelText: 'Ambiente RF padrão (estimativa de distância)',
                  ),
                  items: const <DropdownMenuItem<String>>[
                    DropdownMenuItem(
                      value: 'open',
                      child: Text(
                        'Espaço aberto (pouca atenuação)',
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                    DropdownMenuItem(
                      value: 'office',
                      child: Text(
                        'Escritório / Divisórias (padrão)',
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                    DropdownMenuItem(
                      value: 'walls',
                      child: Text(
                        'Alvenaria / Muitas paredes',
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                  ],
                  onChanged: canWrite
                      ? (v) => setState(() => _environment = v ?? 'office')
                      : null,
                ),
                const SizedBox(height: 12),
                ResponsiveFieldRow(
                  breakpoint: 640,
                  children: <Widget>[
                    TextField(
                      controller: _retentionCtrl,
                      enabled: canWrite,
                      keyboardType: TextInputType.number,
                      decoration: InputDecoration(
                        errorText: _fieldErrors[_retentionCtrl],
                        labelText: 'Retenção roaming (dias)',
                      ),
                    ),
                    TextField(
                      controller: _pingPongCountCtrl,
                      enabled: canWrite,
                      keyboardType: TextInputType.number,
                      decoration: InputDecoration(
                        errorText: _fieldErrors[_pingPongCountCtrl],
                        labelText: 'Trocas ping-pong',
                      ),
                    ),
                    TextField(
                      controller: _pingPongWindowCtrl,
                      enabled: canWrite,
                      keyboardType: TextInputType.number,
                      decoration: InputDecoration(
                        errorText: _fieldErrors[_pingPongWindowCtrl],
                        labelText: 'Janela (min)',
                      ),
                    ),
                  ],
                ),
                if (canWrite) ...<Widget>[
                  const SizedBox(height: 14),
                  SymmetricalActionBar(
                    children: <Widget>[
                      FilledButton.icon(
                        onPressed: state.saving ? null : _save,
                        icon: const Icon(Icons.save_outlined),
                        label: Text(
                          state.saving ? 'Salvando...' : 'Salvar configurações',
                        ),
                      ),
                    ],
                  ),
                ],
              ],
            ),
    );
  }
}
