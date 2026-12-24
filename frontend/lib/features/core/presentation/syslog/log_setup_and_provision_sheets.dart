import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/core/models/log_models.dart';
import 'package:netmonitor_app/features/core/providers/logs_provider.dart';
import 'package:netmonitor_app/features/core/providers/monitors_provider.dart';
import 'package:netmonitor_app/features/core/providers/settings_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

Future<void> showLogSetupGuideSheet(
  BuildContext context,
  WidgetRef ref, {
  int? defaultDeviceId,
}) async {
  await ref.read(coreSettingsProvider.notifier).fetchServerAddresses();
  if (!context.mounted) return;

  await showAdaptiveFormSheet<void>(
    context: context,
    title: 'Configurar envio de Syslog',
    subtitle:
        'Comandos prontos por sistema operacional ou ativação automática.',
    maxWidth: 700,
    builder: (_) => _LogSetupGuideSheetBody(
      parentContext: context,
      defaultDeviceId: defaultDeviceId,
    ),
  );
}

class _LogSetupGuideSheetBody extends ConsumerStatefulWidget {
  const _LogSetupGuideSheetBody({
    required this.parentContext,
    this.defaultDeviceId,
  });

  final BuildContext parentContext;
  final int? defaultDeviceId;

  @override
  ConsumerState<_LogSetupGuideSheetBody> createState() =>
      _LogSetupGuideSheetBodyState();
}

class _LogSetupGuideSheetBodyState
    extends ConsumerState<_LogSetupGuideSheetBody> {
  String? _selectedAddress;
  SetupGuide? _guide;
  bool _failed = false;

  @override
  void initState() {
    super.initState();
    final settings = ref.read(coreSettingsProvider);
    final usable = settings.usableAddresses;
    _selectedAddress =
        (usable.where((a) => a.id == settings.preferredAddressId).firstOrNull ??
                usable.firstOrNull)
            ?.value;
    _loadGuide();
  }

  Future<void> _loadGuide() async {
    final address = _selectedAddress;
    // Comandos com o endereço anterior não ficam na tela enquanto os novos
    // carregam: seriam colados no equipamento.
    setState(() {
      _guide = null;
      _failed = false;
    });
    final guide = await ref
        .read(logsProvider.notifier)
        .fetchSetupGuide(address: address);
    if (!mounted || address != _selectedAddress) return;
    setState(() {
      _guide = guide;
      _failed = guide == null;
    });
  }

  @override
  Widget build(BuildContext context) {
    final settings = ref.watch(coreSettingsProvider);
    final auth = ref.watch(authProvider);
    final guide = _guide;
    // O mesmo endereço pode estar em duas entradas da lista.
    final addresses = <String, String>{};
    for (final a in settings.usableAddresses) {
      addresses.putIfAbsent(a.value!, () => a.label);
    }

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        if (addresses.isNotEmpty) ...<Widget>[
          AppDropdownFormField<String>(
            initialValue: addresses.containsKey(_selectedAddress)
                ? _selectedAddress
                : null,
            decoration: const InputDecoration(
              labelText: 'Endereço deste servidor nos comandos',
            ),
            items: <DropdownMenuItem<String>>[
              for (final MapEntry(key: value, value: label)
                  in addresses.entries)
                DropdownMenuItem<String>(
                  value: value,
                  child: Text(
                    '$label ($value)',
                    overflow: TextOverflow.ellipsis,
                  ),
                ),
            ],
            onChanged: (v) {
              _selectedAddress = v;
              _loadGuide();
            },
          ),
          const SizedBox(height: 12),
        ],
        if (auth.canWrite) ...<Widget>[
          OutlinedButton.icon(
            onPressed: () {
              Navigator.of(context).pop();
              if (widget.parentContext.mounted) {
                showLogAutoProvisionSheet(
                  widget.parentContext,
                  ref,
                  defaultDeviceId: widget.defaultDeviceId,
                );
              }
            },
            icon: const Icon(Icons.auto_fix_high, size: 18),
            label: const Text('Ativar syslog automaticamente via SSH/Telnet'),
          ),
          const SizedBox(height: 14),
        ],
        if (_failed)
          ErrorStateView(
            title: 'Não foi possível montar os comandos',
            message:
                'A central não respondeu. Confira a conexão e tente de novo.',
            onRetry: _loadGuide,
          )
        else if (guide == null)
          const LoadingStateView(message: 'Carregando guia de configuração...')
        else ...<Widget>[
          KeyValueRow(
            label: 'Destino Syslog',
            value: '${guide.serverAddress}:${guide.port}',
            monospace: true,
            copyable: true,
          ),
          const SizedBox(height: 10),
          for (final snippet in guide.snippets) ...<Widget>[
            CodeViewer(title: snippet.label, code: snippet.commands),
            if (snippet.notes != null && snippet.notes!.isNotEmpty) ...<Widget>[
              const SizedBox(height: 4),
              Text(
                snippet.notes!,
                style: context.textTheme.bodySmall?.copyWith(
                  color: context.colorScheme.onSurfaceVariant,
                ),
              ),
            ],
            const SizedBox(height: 12),
          ],
        ],
      ],
    );
  }
}

Future<void> showLogAutoProvisionSheet(
  BuildContext context,
  WidgetRef ref, {
  int? defaultDeviceId,
}) async {
  final devices = ref.read(monitorsProvider).devices;
  if (devices.isEmpty) {
    ScaffoldMessenger.of(context).showSnackBar(
      const SnackBar(
        content: Text('Cadastre ao menos um dispositivo antes de provisionar.'),
      ),
    );
    return;
  }

  await showAdaptiveFormSheet<void>(
    context: context,
    title: 'Ativação automática de Syslog',
    subtitle: 'A senha digitada nunca vai ao banco nem aparece na transcrição.',
    maxWidth: 640,
    builder: (_) => _LogAutoProvisionSheetBody(
      initialDeviceId: defaultDeviceId ?? devices.first.id,
    ),
  );
}

class _LogAutoProvisionSheetBody extends ConsumerStatefulWidget {
  const _LogAutoProvisionSheetBody({required this.initialDeviceId});

  final int initialDeviceId;

  @override
  ConsumerState<_LogAutoProvisionSheetBody> createState() =>
      _LogAutoProvisionSheetBodyState();
}

class _LogAutoProvisionSheetBodyState
    extends ConsumerState<_LogAutoProvisionSheetBody> {
  late int _selectedDeviceId;
  String _protocol = 'ssh';
  String? _osId;
  bool _useSaved = false;
  bool _saveCred = false;
  bool _running = false;
  bool _loadingHints = false;
  bool _hintsFailed = false;
  ProvisionHintsResponse? _hints;
  ProvisionLoggingResponse? _result;
  String? _error;

  final TextEditingController _portCtrl = TextEditingController(text: '22');
  final TextEditingController _userCtrl = TextEditingController();
  final TextEditingController _passCtrl = TextEditingController();
  final TextEditingController _addrCtrl = TextEditingController();
  final TextEditingController _macCtrl = TextEditingController();

  @override
  void initState() {
    super.initState();
    _selectedDeviceId = widget.initialDeviceId;
    _loadHints(_selectedDeviceId);
  }

  @override
  void dispose() {
    // Segurança: descarta a senha em memória ao encerrar o estado do modal.
    _passCtrl.clear();
    _portCtrl.dispose();
    _userCtrl.dispose();
    _passCtrl.dispose();
    _addrCtrl.dispose();
    _macCtrl.dispose();
    super.dispose();
  }

  /// O meio cujo login guardado serve ao protocolo escolhido, para quem pode
  /// usá-lo: só o administrador.
  String? get _savedKind =>
      ref.read(authProvider).canUseSavedDeviceAccess ? _storedKind : null;

  /// O MAC-Telnet entra com o usuário do Telnet.
  String? get _storedKind {
    final kind = _protocol == 'mactelnet' ? 'telnet' : _protocol;
    return _hints?.savedCredentials.contains(kind) == true ? kind : null;
  }

  Future<void> _loadHints(int devId) async {
    // Nada do equipamento anterior fica no formulário: o MAC ou o login dele
    // levaria a ativação ao equipamento errado.
    setState(() {
      _hints = null;
      _loadingHints = true;
      _hintsFailed = false;
      _result = null;
      _error = null;
      _osId = null;
      _useSaved = false;
      _macCtrl.clear();
      _userCtrl.clear();
      _passCtrl.clear();
    });
    final h = await ref.read(logsProvider.notifier).fetchProvisionHints(devId);
    if (!mounted || devId != _selectedDeviceId) return;
    setState(() {
      _hints = h;
      _loadingHints = false;
      _hintsFailed = h == null;
      if (h != null) {
        if (h.serverAddress != null) _addrCtrl.text = h.serverAddress!;
        if (h.macAddress != null) _macCtrl.text = h.macAddress!;
        if (h.operatingSystem != null) _osId = h.operatingSystem;
        if (h.sshOpen) {
          _protocol = 'ssh';
          _portCtrl.text = '22';
        } else if (h.telnetOpen) {
          _protocol = 'telnet';
          _portCtrl.text = '23';
        } else if (!h.layer2Reachable && _protocol == 'mactelnet') {
          _protocol = 'ssh';
          _portCtrl.text = '22';
        }
        _useSaved = _savedKind != null;
      }
    });
  }

  Future<void> _applyProvision() async {
    final savedKind = _useSaved ? _savedKind : null;
    setState(() {
      _running = true;
      _error = null;
      _result = null;
    });
    try {
      final res = await ref
          .read(logsProvider.notifier)
          .provisionDevice(_selectedDeviceId, <String, dynamic>{
            'protocol': _protocol,
            'port': parseIntOrNull(_portCtrl.text),
            'username': _userCtrl.text.trim(),
            'password': _passCtrl.text,
            'savedCredential': savedKind,
            'saveCredential': savedKind == null && _saveCred,
            'operatingSystem': _osId,
            'serverAddress': _addrCtrl.text.trim().isEmpty
                ? null
                : _addrCtrl.text.trim(),
            'macAddress': _macCtrl.text.trim().isEmpty
                ? null
                : _macCtrl.text.trim(),
          });
      if (!mounted) return;
      setState(() {
        _running = false;
        _result = res;
      });
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _running = false;
        _error = describeError(err);
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final devices = ref.watch(monitorsProvider).devices;
    final systems = ref.watch(coreSettingsProvider).operatingSystems;
    final syslogSystems = systems.where((s) => s.supportsSyslog).toList();
    final allowMacTelnet = _hints?.layer2Reachable == true;
    final safeProtocol = (!allowMacTelnet && _protocol == 'mactelnet')
        ? 'ssh'
        : _protocol;
    final savedKind = _savedKind;
    final usingSaved = _useSaved && savedKind != null;
    final canApply =
        !_running &&
        !_loadingHints &&
        (usingSaved ||
            (_userCtrl.text.trim().isNotEmpty && _passCtrl.text.isNotEmpty));

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        if (devices.isNotEmpty)
          AppDropdownFormField<int>(
            initialValue: devices.any((d) => d.id == _selectedDeviceId)
                ? _selectedDeviceId
                : devices.first.id,
            decoration: const InputDecoration(labelText: 'Dispositivo'),
            items: <DropdownMenuItem<int>>[
              for (final d in devices)
                DropdownMenuItem<int>(
                  value: d.id,
                  child: Text(d.name, overflow: TextOverflow.ellipsis),
                ),
            ],
            onChanged: _running
                ? null
                : (v) {
                    if (v != null) {
                      _selectedDeviceId = v;
                      _loadHints(v);
                    }
                  },
          ),
        if (_loadingHints) ...<Widget>[
          const SizedBox(height: 8),
          const LinearProgressIndicator(minHeight: 2),
          const SizedBox(height: 4),
          Text(
            'Sondando o equipamento para preencher os campos...',
            style: context.textTheme.bodySmall,
          ),
        ],
        if (_hintsFailed) ...<Widget>[
          const SizedBox(height: 8),
          InlineErrorPanel(
            message:
                'Não foi possível sondar o equipamento. Preencha os campos à mão ou tente de novo.',
            onRetry: () => _loadHints(_selectedDeviceId),
          ),
        ],
        const SizedBox(height: 12),
        ResponsiveFieldRow(
          breakpoint: 480,
          children: <Widget>[
            AppDropdownFormField<String>(
              key: ValueKey<String>('protocol-$safeProtocol-$allowMacTelnet'),
              initialValue: safeProtocol,
              decoration: const InputDecoration(labelText: 'Protocolo'),
              items: <DropdownMenuItem<String>>[
                const DropdownMenuItem<String>(
                  value: 'ssh',
                  child: Text('SSH', overflow: TextOverflow.ellipsis),
                ),
                const DropdownMenuItem<String>(
                  value: 'telnet',
                  child: Text('Telnet', overflow: TextOverflow.ellipsis),
                ),
                if (allowMacTelnet)
                  const DropdownMenuItem<String>(
                    value: 'mactelnet',
                    child: Text('MAC-Telnet', overflow: TextOverflow.ellipsis),
                  ),
              ],
              onChanged: (v) {
                if (v != null) {
                  setState(() {
                    _protocol = v;
                    _portCtrl.text = switch (v) {
                      'telnet' => '23',
                      'mactelnet' => '20561',
                      _ => '22',
                    };
                    _useSaved = _savedKind != null;
                  });
                }
              },
            ),
            TextField(
              controller: _portCtrl,
              keyboardType: TextInputType.number,
              decoration: const InputDecoration(labelText: 'Porta'),
            ),
          ],
        ),
        if (safeProtocol == 'mactelnet') ...<Widget>[
          const SizedBox(height: 12),
          TextField(
            controller: _macCtrl,
            decoration: const InputDecoration(
              labelText: 'Endereço MAC (MAC-Telnet)',
              hintText: 'AA:BB:CC:DD:EE:FF',
            ),
          ),
        ],
        const SizedBox(height: 12),
        if (syslogSystems.isNotEmpty) ...<Widget>[
          AppDropdownFormField<String?>(
            key: ValueKey<String>('os-$_osId'),
            initialValue: syslogSystems.any((s) => s.id == _osId)
                ? _osId
                : null,
            decoration: const InputDecoration(labelText: 'Sistema operacional'),
            items: <DropdownMenuItem<String?>>[
              const DropdownMenuItem<String?>(
                value: null,
                child: Text(
                  'Detectar automaticamente',
                  overflow: TextOverflow.ellipsis,
                ),
              ),
              for (final s in syslogSystems)
                DropdownMenuItem<String?>(
                  value: s.id,
                  child: Text(s.label, overflow: TextOverflow.ellipsis),
                ),
            ],
            onChanged: (v) => setState(() => _osId = v),
          ),
          const SizedBox(height: 12),
        ],
        TextField(
          controller: _addrCtrl,
          decoration: const InputDecoration(
            labelText: 'Endereço deste servidor (que o equipamento alcança)',
          ),
        ),
        const SizedBox(height: 12),
        if (savedKind != null)
          SwitchListTile(
            contentPadding: EdgeInsets.zero,
            value: _useSaved,
            onChanged: (v) => setState(() => _useSaved = v),
            title: const Text('Usar credencial salva do equipamento'),
          ),
        if (savedKind == null && _storedKind != null) ...<Widget>[
          const NestedPanel(
            tone: SemanticTone.info,
            child: Text(
              'Este equipamento tem uma credencial salva, mas só o '
              'administrador pode usá-la. Informe usuário e senha para '
              'continuar.',
            ),
          ),
          const SizedBox(height: 12),
        ],
        if (!usingSaved) ...<Widget>[
          TextField(
            controller: _userCtrl,
            onChanged: (_) => setState(() {}),
            decoration: const InputDecoration(labelText: 'Usuário'),
          ),
          const SizedBox(height: 10),
          TextField(
            controller: _passCtrl,
            onChanged: (_) => setState(() {}),
            obscureText: true,
            decoration: const InputDecoration(labelText: 'Senha'),
          ),
          // Guardar troca a credencial do equipamento, que é do administrador.
          if (ref.watch(authProvider).canUseSavedDeviceAccess)
            CheckboxListTile(
              contentPadding: EdgeInsets.zero,
              controlAffinity: ListTileControlAffinity.leading,
              value: _saveCred,
              onChanged: (v) => setState(() => _saveCred = v ?? false),
              title: const Text('Lembrar este acesso se a ativação funcionar'),
              subtitle: const Text(
                'O usuário fica no cadastro; a senha, só 30 minutos em memória.',
              ),
            ),
        ],
        if (_error != null) ...<Widget>[
          const SizedBox(height: 8),
          NestedPanel(tone: SemanticTone.error, child: Text(_error!)),
        ],
        if (_result != null) ...<Widget>[
          const SizedBox(height: 12),
          NestedPanel(
            tone: switch (_result!.confirmed) {
              true => SemanticTone.success,
              false => SemanticTone.warning,
              null => SemanticTone.info,
            },
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Text(switch (_result!.confirmed) {
                  true => 'Syslog configurado e confirmado!',
                  false =>
                    'Os comandos rodaram, mas nenhum log chegou até aqui.',
                  null => 'Comandos aplicados no equipamento.',
                }, style: const TextStyle(fontWeight: FontWeight.w700)),
                if (_result!.confirmed == false) ...<Widget>[
                  const SizedBox(height: 4),
                  const Text(
                    'Confira se o equipamento alcança o endereço deste servidor e se um firewall no caminho bloqueia a porta UDP do syslog. A transcrição abaixo mostra se algum comando foi recusado.',
                  ),
                ],
                if (_result!.confirmed == null) ...<Widget>[
                  const SizedBox(height: 4),
                  const Text(
                    'O recebimento de syslog está desligado nesta central, então não deu para confirmar a chegada.',
                  ),
                ],
                if (_result!.persistenceWarning != null) ...<Widget>[
                  const SizedBox(height: 4),
                  Text(_result!.persistenceWarning!),
                ],
              ],
            ),
          ),
          if (_result!.transcript.isNotEmpty) ...<Widget>[
            const SizedBox(height: 10),
            CodeViewer(
              title: 'Transcrição',
              code: _result!.transcript,
              maxHeight: 220,
            ),
          ],
        ],
        const SizedBox(height: 16),
        FilledButton.icon(
          onPressed: canApply ? _applyProvision : null,
          icon: _running
              ? const SizedBox(
                  width: 18,
                  height: 18,
                  child: CircularProgressIndicator(strokeWidth: 2),
                )
              : const Icon(Icons.play_arrow),
          label: Text(
            _running ? 'Configurando o equipamento...' : 'Aplicar configuração',
          ),
        ),
      ],
    );
  }
}
