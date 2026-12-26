import 'dart:async';

import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/servers/models/agent_models.dart';
import 'package:netmonitor_app/features/servers/providers/agents_provider.dart';
import 'package:netmonitor_app/features/servers/utils/server_utils.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Diálogo / bottom sheet de instalação de agente remoto com seleção de endereço,
/// política `AGENT_ALLOW`, comandos copiáveis (systemd/Docker) e detecção SSE ao vivo.
Future<void> showAgentEnrollmentDialog(
  BuildContext context, {
  required AgentView agent,
  required AgentEnrollmentView enrollment,
  List<String> preferredKinds = const <String>[],
}) {
  return showAdaptiveFormSheet<void>(
    context: context,
    title: 'Instalar agente em ${agent.name}',
    subtitle: 'Código de uso único · detecção automática quando conectar',
    maxWidth: 740,
    builder: (_) => _AgentEnrollmentBody(
      agent: agent,
      initialEnrollment: enrollment,
      preferredKinds: preferredKinds,
    ),
  );
}

class _AgentEnrollmentBody extends ConsumerStatefulWidget {
  const _AgentEnrollmentBody({
    required this.agent,
    required this.initialEnrollment,
    required this.preferredKinds,
  });

  final AgentView agent;
  final AgentEnrollmentView initialEnrollment;
  final List<String> preferredKinds;

  @override
  ConsumerState<_AgentEnrollmentBody> createState() =>
      _AgentEnrollmentBodyState();
}

class _AgentEnrollmentBodyState extends ConsumerState<_AgentEnrollmentBody> {
  /// Quanto a digitação dos destinos de banco espera antes de refazer o comando.
  static const Duration _targetsDebounce = Duration(milliseconds: 600);

  late AgentEnrollmentView _enrollment;
  late AgentInstallCommands _commands;
  late InstallPolicyView _policy;
  late TextEditingController _targetsController;
  String? _selectedAddressId;
  bool _connectedNow = false;

  /// O servidor já foi visto fora do ar com o diálogo aberto: a próxima conexão
  /// é a desta instalação. Numa reinstalação ele começa conectado, cai quando o
  /// código é usado e volta.
  late bool _awaitingConnection;
  int _selectedCommandTab = 0;

  /// O comando na tela não corresponde mais ao que está marcado.
  bool _commandsStale = false;
  String? _commandsError;
  int _commandsRequest = 0;
  Timer? _targetsTimer;

  Timer? _expiryTimer;
  late DateTime _expiresAt;
  bool _expired = false;
  bool _renewing = false;

  @override
  void initState() {
    super.initState();
    _adoptEnrollment(widget.initialEnrollment);
    _policy = _commands.policy.allow.isNotEmpty
        ? _commands.policy
        : defaultInstallPolicy();
    _targetsController = TextEditingController(
      text: _policy.databaseTargets.isNotEmpty
          ? _policy.databaseTargets
          : defaultDatabaseTargets,
    );
    _selectedAddressId = _commands.addressId;
    _awaitingConnection = !widget.agent.connected;

    Future<void>.microtask(_bootstrapAddressesAndPolicy);
  }

  /// Passa a valer este código, com os comandos dele e o prazo a partir de agora.
  void _adoptEnrollment(AgentEnrollmentView enrollment) {
    final validity = Duration(seconds: enrollment.expiresInSeconds);
    _enrollment = enrollment;
    _commands = enrollment.commands;
    _expired = false;
    _expiresAt = DateTime.now().add(validity);
    _expiryTimer?.cancel();
    _expiryTimer = Timer(validity, () {
      if (mounted) setState(() => _expired = true);
    });
  }

  Future<void> _renewCode() async {
    setState(() => _renewing = true);
    final notifier = ref.read(agentsProvider.notifier);
    final next = await notifier.reissueEnrollment(widget.agent.id);
    if (!mounted) return;
    setState(() {
      _renewing = false;
      if (next == null) {
        _commandsError = ref.read(agentsProvider).error;
      } else {
        _adoptEnrollment(next);
      }
    });
    // Os comandos do código novo saem com a política salva; os da tela, com o
    // endereço e as permissões que estão marcados.
    if (next != null) await _regenerateCommands();
  }

  Future<void> _bootstrapAddressesAndPolicy() async {
    final notifier = ref.read(agentsProvider.notifier);
    await notifier.fetchServerAddresses();
    if (!mounted) return;
    final addresses = ref.read(agentsProvider).addresses;
    if (addresses.isNotEmpty && widget.preferredKinds.isNotEmpty) {
      ServerAddressOption? preferred;
      for (final kind in widget.preferredKinds) {
        for (final addr in addresses) {
          if (addr.kind == kind) {
            preferred = addr;
            break;
          }
        }
        if (preferred != null) break;
      }
      if (preferred != null && preferred.id != _selectedAddressId) {
        setState(() => _selectedAddressId = preferred!.id);
        await _regenerateCommands();
      }
    }
  }

  @override
  void dispose() {
    _targetsTimer?.cancel();
    _expiryTimer?.cancel();
    _targetsController.dispose();
    super.dispose();
  }

  void _onTargetsChanged(String _) {
    // Um pedido em curso leva os destinos de antes: a resposta dele não vale.
    _commandsRequest++;
    setState(() => _commandsStale = true);
    _targetsTimer?.cancel();
    _targetsTimer = Timer(_targetsDebounce, _regenerateCommands);
  }

  Future<void> _regenerateCommands() async {
    _targetsTimer?.cancel();
    // Só a resposta do último pedido vale: marcar duas permissões seguidas não
    // pode deixar na tela o comando da primeira.
    final request = ++_commandsRequest;
    final missing = missingDatabaseTargetsError(
      _policy.allow,
      _targetsController.text,
    );
    setState(() {
      _commandsStale = true;
      _commandsError = missing;
    });
    if (missing != null) return;
    final updatedPolicy = _policy.copyWith(
      databaseTargets: _targetsController.text.trim(),
    );
    final next = await ref
        .read(agentsProvider.notifier)
        .installCommands(
          code: _enrollment.code,
          addressId: _selectedAddressId,
          policy: updatedPolicy,
        );
    if (!mounted || request != _commandsRequest) return;
    setState(() {
      if (next == null) {
        _commandsError =
            ref.read(agentsProvider).error ??
            'Não foi possível gerar o comando.';
      } else {
        _commands = next;
        _commandsStale = false;
      }
    });
  }

  void _togglePermission(String key, bool checked) {
    if (key == 'read') return;
    final current = List<String>.from(_policy.allow);
    if (checked) {
      if (!current.contains(key)) current.add(key);
    } else {
      current.remove(key);
    }
    setState(() => _policy = _policy.copyWith(allow: current));
    unawaited(_regenerateCommands());
  }

  void _selectAllPermissions() {
    setState(() => _policy = _policy.copyWith(allow: allAgentPermissionKeys()));
    unawaited(_regenerateCommands());
  }

  void _selectReadOnlyPermissions() {
    setState(() => _policy = _policy.copyWith(allow: const <String>['read']));
    unawaited(_regenerateCommands());
  }

  void _selectWindowsPreset() {
    setState(
      () => _policy = _policy.copyWith(
        allow: const <String>['read', 'runner_native'],
      ),
    );
    unawaited(_regenerateCommands());
  }

  @override
  Widget build(BuildContext context) {
    final agentsState = ref.watch(agentsProvider);
    final liveAgent = agentsState.byId(widget.agent.id) ?? widget.agent;

    if (!liveAgent.connected) _awaitingConnection = true;
    if (_awaitingConnection && liveAgent.connected && !_connectedNow) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted) setState(() => _connectedNow = true);
      });
    }

    final addresses = agentsState.addresses;
    ServerAddressOption? selectedAddr;
    for (final a in addresses) {
      if (a.id == _selectedAddressId) {
        selectedAddr = a;
        break;
      }
    }

    final serverUrl = _commands.serverUrl;
    final parsedUri = Uri.tryParse(serverUrl);
    final isInsecurePublic =
        serverUrl.startsWith('http://') &&
        parsedUri != null &&
        !isPrivateHost(parsedUri.host);
    final isVpnAddress = selectedAddr?.kind == 'vpn';
    final expiresMin = (_enrollment.expiresInSeconds / 60).round().clamp(
      1,
      999,
    );
    final codePreview = _enrollment.code.length > 12
        ? '${_enrollment.code.substring(0, 12)}…'
        : _enrollment.code;

    final readyForNativeRunners = liveAgent.host.supportsNativeRunners;
    final readyForDocker = liveAgent.host.docker.available;
    final connectedSummary = readyForNativeRunners && !readyForDocker
        ? 'O agente Windows já se registrou na central e está pronto para métricas e runners nativos.'
        : (liveAgent.host.isWindows && !readyForNativeRunners && !readyForDocker
              ? 'O agente Windows conectou à central para métricas, mas a permissão runner_native não está ativa em AGENT_ALLOW. '
                    'Aplique o preset Windows (read, runner_native) ou acrescente runner_native em '
                    r'C:\ProgramData\NetMonitorAgent\agent.env e reinicie o serviço para usar runners nativos.'
              : (readyForNativeRunners && readyForDocker
                    ? 'O agente Windows já se registrou na central e está pronto para Docker, métricas e runners nativos.'
                    : (liveAgent.host.isWindows && readyForDocker
                          ? 'O agente Windows conectou à central com Docker, mas sem a permissão runner_native para runners nativos.'
                          : 'O agente já se registrou na central e está pronto para Docker, métricas e deploys.')));

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        if (_connectedNow) ...<Widget>[
          NestedPanel(
            tone: SemanticTone.success,
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Row(
                  children: <Widget>[
                    Icon(
                      Icons.check_circle,
                      color: context.semanticColors.success,
                    ),
                    const SizedBox(width: 8),
                    Expanded(
                      child: Text(
                        '${liveAgent.name} conectado!',
                        style: context.textTheme.titleSmall?.copyWith(
                          fontWeight: FontWeight.w700,
                        ),
                      ),
                    ),
                  ],
                ),
                const SizedBox(height: 6),
                Text(connectedSummary),
                const SizedBox(height: 12),
                Wrap(
                  spacing: 8,
                  runSpacing: 8,
                  children: <Widget>[
                    if (readyForDocker || !liveAgent.host.isWindows)
                      FilledButton.icon(
                        onPressed: () {
                          Navigator.of(context).pop();
                          context.go(
                            '/docker?host=${Uri.encodeQueryComponent(liveAgent.hostKey)}',
                          );
                        },
                        icon: const Icon(Icons.view_in_ar_outlined),
                        label: const Text('Abrir Docker'),
                      ),
                    if (readyForNativeRunners ||
                        liveAgent.host.supportsDockerRunners)
                      FilledButton.icon(
                        onPressed: () {
                          Navigator.of(context).pop();
                          context.go('/deploys/runners');
                        },
                        icon: const Icon(Icons.directions_run_outlined),
                        label: const Text('Abrir Runners do GitHub'),
                      ),
                  ],
                ),
              ],
            ),
          ),
          const SizedBox(height: 16),
        ] else if (_expired) ...<Widget>[
          NestedPanel(
            tone: SemanticTone.warning,
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                const Text(
                  'O código venceu e a central vai recusar os comandos abaixo. '
                  'Gere outro para continuar a instalação.',
                ),
                const SizedBox(height: 10),
                FilledButton.icon(
                  onPressed: _renewing ? null : _renewCode,
                  icon: const Icon(Icons.key_outlined, size: 18),
                  label: const Text('Gerar novo código'),
                ),
              ],
            ),
          ),
          const SizedBox(height: 14),
        ] else ...<Widget>[
          NestedPanel(
            tone: SemanticTone.info,
            child: Row(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Icon(
                  Icons.key_outlined,
                  size: 20,
                  color: context.semanticColors.info,
                ),
                const SizedBox(width: 10),
                Expanded(
                  child: Text(
                    'Código único ($codePreview) válido por $expiresMin min, até ${formatClockTime(_expiresAt)}. '
                    'Ele deixa de valer assim que o servidor conectar pela primeira vez.',
                    style: context.textTheme.bodySmall,
                  ),
                ),
              ],
            ),
          ),
          const SizedBox(height: 14),
        ],

        if (addresses.isNotEmpty) ...<Widget>[
          AppDropdownFormField<String?>(
            key: ValueKey<String?>(_selectedAddressId),
            initialValue: addresses.any((a) => a.id == _selectedAddressId)
                ? _selectedAddressId
                : null,
            decoration: const InputDecoration(
              labelText: 'Endereço da central',
              helperText: 'O agente disca para fora até este endereço.',
            ),
            items: <DropdownMenuItem<String?>>[
              const DropdownMenuItem<String?>(
                value: null,
                child: Text(
                  'Padrão configurado na central',
                  overflow: TextOverflow.ellipsis,
                ),
              ),
              ...addresses.map(
                (addr) => DropdownMenuItem<String?>(
                  value: addr.id,
                  child: Text(
                    '${addr.label} (${addr.host})',
                    overflow: TextOverflow.ellipsis,
                  ),
                ),
              ),
            ],
            onChanged: (value) {
              setState(() => _selectedAddressId = value);
              unawaited(_regenerateCommands());
            },
          ),
          const SizedBox(height: 12),
        ] else if (_commands.addressId == null) ...<Widget>[
          NestedPanel(
            tone: SemanticTone.secondary,
            child: Text(
              'Usando endereço padrão da central ($serverUrl). '
              'Você pode configurar endereços adicionais em Configurações > Conectividade.',
              style: context.textTheme.bodySmall,
            ),
          ),
          const SizedBox(height: 12),
        ],

        if (isVpnAddress) ...<Widget>[
          NestedPanel(
            tone: SemanticTone.info,
            child: Text(
              'Este endereço usa a VPN da central. O servidor remoto precisa já estar dentro do túnel WireGuard para alcançá-lo.',
              style: context.textTheme.bodySmall,
            ),
          ),
          const SizedBox(height: 12),
        ],

        if (isInsecurePublic) ...<Widget>[
          NestedPanel(
            tone: SemanticTone.warning,
            child: Row(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Icon(
                  Icons.warning_amber_rounded,
                  color: context.semanticColors.warning,
                  size: 20,
                ),
                const SizedBox(width: 8),
                Expanded(
                  child: Text(
                    'Atenção: o endereço $serverUrl usa HTTP sem TLS fora da rede privada. '
                    'Prefira HTTPS ou a VPN do NetMonitor pela internet.',
                    style: context.textTheme.bodySmall,
                  ),
                ),
              ],
            ),
          ),
          const SizedBox(height: 12),
        ],

        // Política local AGENT_ALLOW
        NestedPanel(
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: <Widget>[
              Wrap(
                spacing: 8,
                runSpacing: 8,
                alignment: WrapAlignment.spaceBetween,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: <Widget>[
                  Text(
                    'Permissões locais (AGENT_ALLOW)',
                    style: context.textTheme.titleSmall?.copyWith(
                      fontWeight: FontWeight.w700,
                    ),
                  ),
                  Wrap(
                    spacing: 6,
                    children: <Widget>[
                      TextButton(
                        onPressed: _selectAllPermissions,
                        child: const Text('Tudo'),
                      ),
                      TextButton(
                        onPressed: _selectReadOnlyPermissions,
                        child: const Text('Só leitura'),
                      ),
                    ],
                  ),
                ],
              ),
              const SizedBox(height: 6),
              Text(
                'A política local no servidor é soberana: a central nunca consegue ampliá-la remotamente.',
                style: context.textTheme.bodySmall?.copyWith(
                  color: context.colorScheme.onSurfaceVariant,
                ),
              ),
              const SizedBox(height: 10),
              Wrap(
                spacing: 8,
                runSpacing: 8,
                children: agentPermissionsCatalog
                    .map((perm) {
                      final selected =
                          perm.key == 'read' ||
                          _policy.allow.contains(perm.key);
                      return FilterChip(
                        selected: selected,
                        label: Text(perm.label),
                        tooltip: perm.description,
                        onSelected: perm.key == 'read'
                            ? null
                            : (checked) => _togglePermission(perm.key, checked),
                      );
                    })
                    .toList(growable: false),
              ),
              if (_policy.allow.contains('database')) ...<Widget>[
                const SizedBox(height: 12),
                TextField(
                  controller: _targetsController,
                  decoration: InputDecoration(
                    labelText: 'Destinos de banco (AGENT_DATABASE_TARGETS)',
                    hintText: defaultDatabaseTargets,
                    helperText:
                        'IP:porta ou faixa:porta, separados por vírgula. Só redes privadas.',
                    helperMaxLines: 2,
                    errorText: missingDatabaseTargetsError(
                      _policy.allow,
                      _targetsController.text,
                    ),
                    errorMaxLines: 3,
                  ),
                  onChanged: _onTargetsChanged,
                  onEditingComplete: _regenerateCommands,
                ),
              ],
            ],
          ),
        ),
        const SizedBox(height: 14),

        SegmentedButton<int>(
          showSelectedIcon: false,
          segments: const <ButtonSegment<int>>[
            ButtonSegment<int>(
              value: 0,
              label: Text(
                'systemd (Linux)',
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
              ),
              icon: Icon(Icons.terminal, size: 17),
            ),
            ButtonSegment<int>(
              value: 1,
              label: Text(
                'Docker',
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
              ),
              icon: Icon(Icons.view_in_ar_outlined, size: 17),
            ),
            ButtonSegment<int>(
              value: 2,
              label: Text(
                'Windows (PowerShell)',
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
              ),
              icon: Icon(Icons.window_outlined, size: 17),
            ),
          ],
          selected: <int>{_selectedCommandTab},
          onSelectionChanged: (set) =>
              setState(() => _selectedCommandTab = set.first),
        ),
        const SizedBox(height: 12),

        if (_selectedCommandTab == 2 &&
            !_policy.allow.contains('runner_native')) ...<Widget>[
          NestedPanel(
            tone: SemanticTone.warning,
            padding: const EdgeInsets.all(12),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: <Widget>[
                Row(
                  children: <Widget>[
                    Icon(
                      Icons.warning_amber_rounded,
                      size: 18,
                      color: context.semanticColors
                          .resolve(SemanticTone.warning, context.colorScheme)
                          .foreground,
                    ),
                    const SizedBox(width: 8),
                    Expanded(
                      child: Text(
                        'Permissão runner_native desativada',
                        style: context.textTheme.titleSmall?.copyWith(
                          fontWeight: FontWeight.w700,
                        ),
                      ),
                    ),
                  ],
                ),
                const SizedBox(height: 6),
                Text(
                  'A política atual (AGENT_ALLOW) ainda não inclui runner_native. '
                  'Sem ela, o agente Windows conecta apenas para métricas e não '
                  'poderá executar runners nativos do GitHub.',
                  style: context.textTheme.bodySmall,
                ),
                const SizedBox(height: 10),
                FilledButton.icon(
                  onPressed: _selectWindowsPreset,
                  icon: const Icon(Icons.window_outlined, size: 18),
                  label: const Text(
                    'Aplicar preset Windows (read, runner_native)',
                  ),
                ),
              ],
            ),
          ),
          const SizedBox(height: 12),
        ],

        // Sem comando do que está marcado, o antigo não fica à mão: ele
        // instalaria com outras permissões.
        if (_commandsError case final error?)
          InlineErrorPanel(message: error, onRetry: _regenerateCommands)
        else ...<Widget>[
          if (_commandsStale)
            const Padding(
              padding: EdgeInsets.symmetric(vertical: 12),
              child: LinearProgressIndicator(),
            ),
          IgnorePointer(
            ignoring: _commandsStale || _expired,
            child: Opacity(
              opacity: _commandsStale || _expired ? 0.5 : 1,
              child: CodeViewer(
                title: switch (_selectedCommandTab) {
                  0 => 'Instalar como serviço systemd (recomendado no Linux)',
                  1 => 'Executar como container Docker',
                  _ => 'Instalar no Windows (PowerShell)',
                },
                code: switch (_selectedCommandTab) {
                  0 => _commands.systemdCommand,
                  1 => _commands.dockerCommand,
                  _ => _commands.powershell,
                },
                maxHeight: 260,
              ),
            ),
          ),
          const SizedBox(height: 8),
          if (_selectedCommandTab == 2)
            NestedPanel(
              tone: SemanticTone.info,
              padding: const EdgeInsets.all(12),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: <Widget>[
                  Row(
                    children: <Widget>[
                      Icon(
                        Icons.window_outlined,
                        size: 18,
                        color: context.semanticColors
                            .resolve(SemanticTone.info, context.colorScheme)
                            .foreground,
                      ),
                      const SizedBox(width: 8),
                      Expanded(
                        child: Text(
                          'Instalação nativa como Windows Service (sem Docker)',
                          style: context.textTheme.titleSmall?.copyWith(
                            fontWeight: FontWeight.w700,
                          ),
                        ),
                      ),
                    ],
                  ),
                  const SizedBox(height: 6),
                  Text(
                    'O script instala o netmonitor-agent.exe como Windows Service '
                    '(NetMonitorAgent) com reinício automático e autoatualização segura. '
                    'Para testes rápidos no terminal sem criar serviço, defina '
                    r'$env:AGENT_MODE="console" antes de executar o comando. '
                    'Assim que o agente Windows conectar, esta janela atualiza automaticamente.',
                    style: context.textTheme.bodySmall,
                  ),
                ],
              ),
            )
          else
            Text(
              _selectedCommandTab == 0
                  ? 'Rode no servidor, com sudo. Numa reinstalação, as variáveis acrescentadas à mão no agent.env são mantidas.'
                  : 'Rode no servidor. Um container netmonitor-agent já existente é substituído: repita no comando as variáveis que você tenha acrescentado à mão.',
              style: context.textTheme.bodySmall,
            ),
        ],
      ],
    );
  }
}
