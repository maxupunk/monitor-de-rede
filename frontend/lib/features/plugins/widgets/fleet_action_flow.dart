import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/core/utils/plugin_presentation.dart';
import 'package:netmonitor_app/features/plugins/models/plugin_models.dart';
import 'package:netmonitor_app/features/plugins/providers/plugin_apps_provider.dart';
import 'package:netmonitor_app/features/plugins/providers/plugins_provider.dart';
import 'package:netmonitor_app/features/plugins/utils/fleet_items_logic.dart';
import 'package:netmonitor_app/features/plugins/utils/plugin_settings_logic.dart';
import 'package:netmonitor_app/features/plugins/widgets/fleet_actions.dart';
import 'package:netmonitor_app/features/plugins/widgets/plugin_fleet_helpers.dart';
import 'package:netmonitor_app/features/plugins/widgets/plugin_output_view.dart';
import 'package:netmonitor_app/features/plugins/widgets/plugin_settings_form.dart';
import 'package:netmonitor_app/shared/device_access/device_access.dart'
    hide CredentialView;
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Assistente de ação em lote na frota (`FleetActionFlow.vue`):
/// 4 etapas: `form` -> `review` (prévia) -> `running` (SSE) -> `done` (com
/// apply-patch e a sugestão do resultado, como o plano de canais).
///
/// Executa sempre pelo id da ação de frota (`fleetAction.id`): é ele que o
/// backend resolve; o formulário vem do esquema da ação de dispositivo que ela
/// roda. `direct` = o pedido já diz o que muda (ex.: "Desativar rede"): sem
/// formulário, só os equipamentos e a revisão.
Future<void> showFleetActionFlow({
  required BuildContext context,
  required FleetView fleet,
  required PluginFleetAction fleetAction,
  String? title,
  Map<String, dynamic> initialParams = const <String, dynamic>{},
  List<int>? preselectedDeviceIds,
  bool direct = false,
  Map<String, dynamic>? summary,
  String? notice,
  Map<int, Map<String, dynamic>>? deviceParams,
}) {
  return showAdaptiveFormSheet<void>(
    context: context,
    title: title ?? fleetAction.title,
    subtitle:
        fleetAction.description ?? 'Execução em frota · ${fleet.plugin.name}',
    maxWidth: 680,
    builder: (_) => _FleetActionFlowBody(
      fleet: fleet,
      fleetAction: fleetAction,
      initialParams: initialParams,
      preselectedDeviceIds: preselectedDeviceIds,
      direct: direct,
      summary: summary,
      notice: notice,
      deviceParams: deviceParams,
    ),
  );
}

enum _FlowStep { form, review, running, done }

class _FleetActionFlowBody extends ConsumerStatefulWidget {
  const _FleetActionFlowBody({
    required this.fleet,
    required this.fleetAction,
    this.initialParams = const <String, dynamic>{},
    this.preselectedDeviceIds,
    this.direct = false,
    this.summary,
    this.notice,
    this.deviceParams,
  });

  final FleetView fleet;
  final PluginFleetAction fleetAction;
  final Map<String, dynamic> initialParams;
  final List<int>? preselectedDeviceIds;
  final bool direct;

  /// O que um botão pronto muda, para a revisão (sem ele, os parâmetros).
  final Map<String, dynamic>? summary;

  /// Um aviso no topo do formulário (ex.: os roteadores diferem em algo).
  final String? notice;

  /// Parâmetros de cada equipamento por cima dos comuns (o item como cada um
  /// o tem).
  final Map<int, Map<String, dynamic>>? deviceParams;

  /// Os parâmetros por equipamento só dos marcados.
  Map<int, Map<String, dynamic>>? deviceParamsFor(Iterable<int> ids) {
    final all = deviceParams;
    if (all == null) return null;
    // Os do item passam pela mesma normalização do formulário (tipos do
    // esquema), **sem** tirar os vazios: o backend os põe por cima dos
    // comuns, e um campo que sumisse daqui viria do primeiro roteador.
    final schema = deviceActionOf(fleet.plugin, fleetAction)?.paramsSchema;
    final picked = <int, Map<String, dynamic>>{
      for (final id in ids)
        if (all[id] != null)
          id: normalizePluginFormParams(schema, all[id]!, omitEmpty: false),
    };
    return picked.isEmpty ? null : picked;
  }

  @override
  ConsumerState<_FleetActionFlowBody> createState() =>
      _FleetActionFlowBodyState();
}

class _FleetActionFlowBodyState extends ConsumerState<_FleetActionFlowBody> {
  final _formKey = GlobalKey<FormState>();
  _FlowStep _step = _FlowStep.form;
  late Map<String, dynamic> _params;
  late Set<int> _selectedDevices;
  bool _confirmWrite = false;
  bool _submitting = false;
  int? _previewBatchId;
  int? _runBatchId;
  String? _error;

  /// A ação de dispositivo que a de frota roda: o esquema do formulário e se
  /// ela escreve.
  late final PluginAction? _deviceAction = deviceActionOf(
    widget.fleet.plugin,
    widget.fleetAction,
  );

  Map<String, dynamic>? get _schema => _deviceAction?.paramsSchema;
  bool get _isWrite => _deviceAction?.isWrite ?? false;
  String? get _preview => widget.fleetAction.preview;

  @override
  void initState() {
    super.initState();
    _params = <String, dynamic>{
      ...pluginSchemaDefaults(_schema),
      ...widget.initialParams,
    };
    _selectedDevices = widget.preselectedDeviceIds != null
        ? Set<int>.from(widget.preselectedDeviceIds!)
        : widget.fleet.members
              .where((m) => m.credentialsReady)
              .map((m) => m.deviceId)
              .toSet();
  }

  Future<void> _startPreviewOrRun() async {
    if (!widget.direct && !(_formKey.currentState?.validate() ?? false)) {
      return;
    }
    if (_selectedDevices.isEmpty) {
      setState(() => _error = 'Selecione ao menos um equipamento.');
      return;
    }
    setState(() {
      _submitting = true;
      _error = null;
    });
    final normalized = normalizePluginFormParams(_schema, _params);
    try {
      if (_isWrite && _preview != null) {
        final batchId = await ref
            .read(pluginAppsProvider.notifier)
            .runAction(
              pluginId: widget.fleet.plugin.id,
              action: _preview!,
              deviceIds: _selectedDevices.toList(growable: false),
              confirmWrite: false,
              params: normalized,
              deviceParams: widget.deviceParamsFor(_selectedDevices),
            );
        if (mounted) {
          setState(() {
            _previewBatchId = batchId;
            _step = _FlowStep.review;
            _submitting = false;
          });
        }
      } else {
        await _launchFinalRun(normalized, _selectedDevices.toList());
      }
    } catch (err) {
      if (mounted) {
        setState(() {
          _submitting = false;
          _error = describeError(err);
        });
      }
    }
  }

  Future<void> _launchFinalRun(
    Map<String, dynamic> params,
    List<int> deviceIds,
  ) async {
    setState(() {
      _submitting = true;
      _error = null;
    });
    try {
      final batchId = await ref
          .read(pluginAppsProvider.notifier)
          .runAction(
            pluginId: widget.fleet.plugin.id,
            action: widget.fleetAction.id,
            deviceIds: deviceIds,
            confirmWrite: _isWrite,
            params: params,
            deviceParams: widget.deviceParamsFor(deviceIds),
          );
      if (mounted) {
        setState(() {
          _runBatchId = batchId;
          _step = _FlowStep.running;
          _submitting = false;
        });
      }
    } catch (err) {
      if (mounted) {
        setState(() {
          _submitting = false;
          _error = describeError(err);
        });
      }
    }
  }

  /// Uma ação do rodapé por vez, com a falha à vista.
  Future<void> _guarded(Future<void> Function() op) async {
    if (_submitting) return;
    setState(() {
      _submitting = true;
      _error = null;
    });
    try {
      await op();
    } catch (err) {
      if (mounted) setState(() => _error = describeError(err));
    } finally {
      if (mounted) setState(() => _submitting = false);
    }
  }

  Future<void> _applyFollowUp(FleetFollowUp followUp) async {
    setState(() {
      _submitting = true;
      _error = null;
    });
    try {
      final batchId = await applyFleetFollowUp(
        context: context,
        ref: ref,
        fleet: widget.fleet,
        followUp: followUp,
      );
      if (!mounted) return;
      setState(() {
        _submitting = false;
        if (batchId != null) {
          _runBatchId = batchId;
          _step = _FlowStep.running;
        }
      });
    } catch (err) {
      if (mounted) {
        setState(() {
          _submitting = false;
          _error = describeError(err);
        });
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    final appsState = ref.watch(pluginAppsProvider);
    final pluginId = widget.fleet.plugin.id;
    final previewBatch = appsState.batchById(pluginId, _previewBatchId);
    final runBatch = appsState.batchById(pluginId, _runBatchId);

    if (_step == _FlowStep.running && runBatch != null && !runBatch.isRunning) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted && _step == _FlowStep.running) {
          setState(() => _step = _FlowStep.done);
          if (_isWrite) {
            ref.read(pluginAppsProvider.notifier).loadFleet(pluginId);
          }
        }
      });
    }

    if (_step == _FlowStep.form) {
      final liveFleet =
          ref.watch(pluginAppsProvider).fleets[pluginId] ?? widget.fleet;
      if (_deviceAction == null) {
        return const ErrorStateView(
          title: 'Ação indisponível',
          message:
              'O plugin não traz a ação que este botão executa. Atualize o plugin.',
        );
      }
      final statusAction = widget.fleet.plugin.fleet?.statusAction;
      final currentPath = widget.fleetAction.current;
      final statusBatch = statusAction == null
          ? null
          : appsState.latestBatch(pluginId, statusAction);
      final current = currentPath == null
          ? const <int, Map<String, dynamic>>{}
          : currentByDevice(outputsByDevice(statusBatch), currentPath);
      final formSchema = pluginSchemaForPresentGroups(
        _schema,
        onlyFieldsOf(
          _selectedDevices
              .map((id) => current[id])
              .whereType<Map<String, dynamic>>(),
        ),
      );
      final reading =
          statusAction != null &&
          appsState.hasRunningBatch(pluginId, statusAction);
      return Form(
        key: _formKey,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          mainAxisSize: MainAxisSize.min,
          children: <Widget>[
            if (_error != null) ...<Widget>[
              NestedPanel(tone: SemanticTone.error, child: Text(_error!)),
              const SizedBox(height: 10),
            ],
            if (widget.notice != null) ...<Widget>[
              NestedPanel(
                tone: SemanticTone.warning,
                child: Text(widget.notice!),
              ),
              const SizedBox(height: 10),
            ],
            if (currentPath != null &&
                statusAction != null &&
                statusBatch == null)
              Padding(
                padding: const EdgeInsets.only(bottom: 12),
                child: NestedPanel(
                  tone: SemanticTone.info,
                  child: Wrap(
                    spacing: 8,
                    runSpacing: 8,
                    crossAxisAlignment: WrapCrossAlignment.center,
                    children: <Widget>[
                      const Text(
                        'Ainda não há leitura dos equipamentos: leia para ver como estão hoje.',
                      ),
                      OutlinedButton.icon(
                        onPressed: reading
                            ? null
                            : () => runPluginFleetOp(
                                context,
                                () => refreshPluginFleetStatus(
                                  ref,
                                  pluginId,
                                  liveFleet,
                                ),
                              ),
                        icon: const Icon(Icons.sync, size: 18),
                        label: Text(reading ? 'Lendo…' : 'Ler agora'),
                      ),
                    ],
                  ),
                ),
              ),
            if (widget.direct)
              _DirectSummary(
                schema: _schema,
                values: widget.summary ?? widget.initialParams,
              )
            else if (formSchema != null) ...<Widget>[
              if (current.isNotEmpty)
                _CurrentValues(
                  schema: _schema,
                  current: current,
                  members: liveFleet.members,
                  selected: _selectedDevices,
                ),
              PluginSettingsForm(
                // A chave é o conjunto de campos visíveis: estável entre as
                // reconstruções (digitar não recria o formulário), muda só
                // quando a seleção muda o que aparece.
                key: ValueKey<String>(
                  ((formSchema['properties'] as Map?)?.keys ?? const <Object>[])
                      .join(','),
                ),
                schema: formSchema,
                values: _params,
                onChanged: (next) => setState(() => _params = next),
                onRevealSecret: (fieldName, revealAction) async {
                  // A senha vem de um equipamento marcado (que tem o item);
                  // só sem nenhum deles, de qualquer um com acesso.
                  final ready =
                      liveFleet.members
                          .where(
                            (m) =>
                                m.credentialsReady &&
                                _selectedDevices.contains(m.deviceId),
                          )
                          .firstOrNull ??
                      liveFleet.members
                          .where((m) => m.credentialsReady)
                          .firstOrNull;
                  if (ready == null) return null;
                  try {
                    final out = await ref
                        .read(pluginsProvider.notifier)
                        .revealSecret(
                          deviceId: ready.deviceId,
                          pluginId: pluginId,
                          action: revealAction,
                          // A senha é da rede como está no roteador: se o
                          // nome está sendo trocado, vale o atual.
                          params: <String, dynamic>{
                            ..._params,
                            if ('${_params['original_ssid'] ?? ''}'.isNotEmpty)
                              'ssid': _params['original_ssid'],
                          },
                        );
                    return out[fieldName]?.toString() ??
                        out['password']?.toString();
                  } catch (err) {
                    if (mounted) {
                      setState(() => _error = describeError(err));
                    }
                    return null;
                  }
                },
              ),
              const SizedBox(height: 12),
            ],
            Text(
              'Equipamentos (${_selectedDevices.length}/${liveFleet.members.length})',
              style: context.textTheme.titleSmall?.copyWith(
                fontWeight: FontWeight.w700,
              ),
            ),
            const SizedBox(height: 6),
            for (final member in liveFleet.members)
              CheckboxListTile(
                contentPadding: EdgeInsets.zero,
                dense: true,
                value: _selectedDevices.contains(member.deviceId),
                onChanged: (v) {
                  setState(() {
                    if (v == true) {
                      _selectedDevices.add(member.deviceId);
                    } else {
                      _selectedDevices.remove(member.deviceId);
                    }
                  });
                },
                title: Text(member.deviceName),
                subtitle: Text(member.ipAddress),
                secondary: !member.credentialsReady
                    ? TextButton(
                        onPressed: () async {
                          final ok = await showDeviceAccessDialog(
                            context: context,
                            ref: ref,
                            deviceId: member.deviceId,
                            lockedTransport: member.missingTransport,
                          );
                          if (ok && mounted) {
                            await ref
                                .read(pluginAppsProvider.notifier)
                                .loadFleet(pluginId);
                          }
                        },
                        child: const Text('Acesso'),
                      )
                    : null,
              ),
            if (_isWrite && _preview == null) ...<Widget>[
              const SizedBox(height: 8),
              NestedPanel(
                tone: SemanticTone.error,
                child: Material(
                  type: MaterialType.transparency,
                  child: CheckboxListTile(
                    contentPadding: EdgeInsets.zero,
                    value: _confirmWrite,
                    onChanged: (v) => setState(() => _confirmWrite = v == true),
                    title: const Text(
                      'Confirmo que esta ação altera a configuração real nos equipamentos selecionados.',
                      style: TextStyle(
                        fontSize: 13,
                        fontWeight: FontWeight.w600,
                      ),
                    ),
                  ),
                ),
              ),
            ],
            const SizedBox(height: 14),
            Row(
              mainAxisAlignment: MainAxisAlignment.end,
              children: <Widget>[
                TextButton(
                  onPressed: () => Navigator.of(context).pop(),
                  child: const Text('Cancelar'),
                ),
                const SizedBox(width: 8),
                FilledButton.icon(
                  onPressed:
                      _submitting ||
                          (_isWrite && _preview == null && !_confirmWrite)
                      ? null
                      : _startPreviewOrRun,
                  icon: _submitting
                      ? const SizedBox(
                          width: 16,
                          height: 16,
                          child: CircularProgressIndicator(strokeWidth: 2),
                        )
                      : Icon(
                          _isWrite && _preview != null
                              ? Icons.preview_outlined
                              : Icons.play_arrow,
                          size: 18,
                        ),
                  label: Text(
                    _isWrite && _preview != null
                        ? 'Revisar alterações'
                        : (_isWrite ? 'Aplicar' : 'Executar'),
                  ),
                ),
              ],
            ),
          ],
        ),
      );
    }

    if (_step == _FlowStep.review) {
      final succeededIds = (previewBatch?.devices ?? const <BatchDevice>[])
          .where((d) => d.status == 'succeeded')
          .map((d) => d.deviceId)
          .toList(growable: false);
      final unchanged = nothingToChange(previewBatch);
      return Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        mainAxisSize: MainAxisSize.min,
        children: <Widget>[
          if (_error != null) ...<Widget>[
            NestedPanel(tone: SemanticTone.error, child: Text(_error!)),
            const SizedBox(height: 10),
          ],
          if (previewBatch == null || previewBatch.isRunning) ...<Widget>[
            const LoadingStateView(message: 'Calculando o que vai mudar...'),
            Align(
              alignment: Alignment.centerRight,
              child: TextButton(
                onPressed: () => setState(() => _step = _FlowStep.form),
                child: const Text('Voltar'),
              ),
            ),
          ] else ...<Widget>[
            for (final d in previewBatch.devices) ...<Widget>[
              NestedPanel(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: <Widget>[
                    Row(
                      children: <Widget>[
                        Expanded(
                          child: Text(
                            d.deviceName,
                            style: const TextStyle(fontWeight: FontWeight.w700),
                          ),
                        ),
                        SemanticChip(
                          label: batchStatusPresentation(d.status).label,
                          tone: batchStatusPresentation(d.status).tone,
                          compact: true,
                        ),
                      ],
                    ),
                    if (d.error != null) Text(d.error!),
                    if (d.output != null) ...<Widget>[
                      const SizedBox(height: 6),
                      PluginOutputView(
                        output: d.output,
                        labels:
                            widget.fleet.plugin
                                .actionByName(_preview ?? '')
                                ?.labels ??
                            const <String, String>{},
                      ),
                    ],
                  ],
                ),
              ),
              const SizedBox(height: 8),
            ],
            if (succeededIds.isNotEmpty &&
                succeededIds.length < previewBatch.devices.length) ...<Widget>[
              NestedPanel(
                tone: SemanticTone.warning,
                child: Text(
                  '${countNoun(previewBatch.devices.length - succeededIds.length, 'equipamento não respondeu e fica', 'equipamentos não responderam e ficam')} de fora desta alteração.',
                ),
              ),
              const SizedBox(height: 8),
            ],
            if (unchanged) ...<Widget>[
              const NestedPanel(
                tone: SemanticTone.success,
                child: Text(
                  'Nada muda: os equipamentos já estão assim. Volte e ajuste o que quiser mudar.',
                ),
              ),
              const SizedBox(height: 8),
            ],
            const SizedBox(height: 12),
            Wrap(
              alignment: WrapAlignment.end,
              spacing: 8,
              runSpacing: 8,
              children: <Widget>[
                TextButton(
                  onPressed: () => setState(() {
                    _step = _FlowStep.form;
                    _error = null;
                  }),
                  child: const Text('Voltar'),
                ),
                FilledButton.icon(
                  onPressed: succeededIds.isEmpty || _submitting || unchanged
                      ? null
                      : () => _launchFinalRun(
                          normalizePluginFormParams(_schema, _params),
                          succeededIds,
                        ),
                  icon: const Icon(Icons.check, size: 18),
                  label: Text(
                    unchanged
                        ? 'Nada a aplicar'
                        : 'Aplicar agora (${succeededIds.length})',
                  ),
                ),
              ],
            ),
          ],
        ],
      );
    }

    // Running / Done
    final batch = runBatch;
    final doneCount = (batch?.devices ?? const <BatchDevice>[])
        .where((d) => d.status != 'running' && d.status != 'pending')
        .length;
    final okCount = (batch?.devices ?? const <BatchDevice>[])
        .where((d) => d.status == 'succeeded')
        .length;
    final total = batch?.devices.length ?? _selectedDevices.length;
    // Terminado é cheio, mesmo sem equipamento no lote; sem saber o total,
    // a barra fica indeterminada só enquanto o lote roda.
    final progress = batch != null && !batch.isRunning
        ? 1.0
        : (total > 0 ? doneCount / total : null);

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[
        LinearProgressIndicator(value: progress),
        const SizedBox(height: 8),
        Text(
          batch == null
              ? 'Iniciando lote...'
              : batch.isRunning
              ? '${batchStatusPresentation(batch.status).label} · $doneCount de $total prontos'
              : '${batchStatusPresentation(batch.status).label} · deu certo em $okCount de ${countNoun(total, 'equipamento', 'equipamentos')}',
          style: context.textTheme.bodySmall?.copyWith(
            fontWeight: FontWeight.w700,
          ),
        ),
        const SizedBox(height: 12),
        if (batch != null) ...<Widget>[
          for (final d in batch.devices) ...<Widget>[
            Builder(
              builder: (_) {
                final step = d.runId != null
                    ? appsState.lastSteps[d.runId!]
                    : null;
                final pres = batchStatusPresentation(d.status);
                return NestedPanel(
                  padding: const EdgeInsets.all(10),
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: <Widget>[
                      Row(
                        children: <Widget>[
                          Expanded(
                            child: Text(
                              d.deviceName,
                              style: const TextStyle(
                                fontWeight: FontWeight.w700,
                              ),
                            ),
                          ),
                          SemanticChip(
                            label: pres.label,
                            tone: pres.tone,
                            compact: true,
                          ),
                        ],
                      ),
                      if (step != null && d.status == 'running')
                        Text(step.request, style: context.textTheme.labelSmall),
                      if (d.error != null)
                        Text(
                          d.error!,
                          style: TextStyle(color: context.colorScheme.error),
                        ),
                    ],
                  ),
                );
              },
            ),
            const SizedBox(height: 6),
          ],
          if (batch.result != null) ...<Widget>[
            const SizedBox(height: 8),
            PluginOutputView(
              output: batch.result,
              labels: widget.fleetAction.labels,
              formats: widget.fleetAction.formats,
              order: widget.fleetAction.order,
            ),
          ],
          if (batch.error != null) ...<Widget>[
            const SizedBox(height: 8),
            NestedPanel(tone: SemanticTone.error, child: Text(batch.error!)),
          ],
        ],
        if (_error != null) ...<Widget>[
          const SizedBox(height: 8),
          NestedPanel(tone: SemanticTone.error, child: Text(_error!)),
        ],
        const SizedBox(height: 12),
        Wrap(
          alignment: WrapAlignment.end,
          spacing: 8,
          runSpacing: 8,
          children: <Widget>[
            if (batch != null && batch.isRunning)
              OutlinedButton(
                onPressed: _submitting
                    ? null
                    : () => _guarded(
                        () => ref
                            .read(pluginAppsProvider.notifier)
                            .cancelBatch(batch.id),
                      ),
                child: const Text('Cancelar lote'),
              ),
            if (batch != null && !batch.isRunning)
              if (followUpOf(batch.result) case final followUp?) ...<Widget>[
                FilledButton.icon(
                  style: FilledButton.styleFrom(
                    backgroundColor: context.semanticColors.plugin,
                    foregroundColor: context.semanticColors.onPlugin,
                  ),
                  onPressed: _submitting
                      ? null
                      : () => _applyFollowUp(followUp),
                  icon: const Icon(Icons.done_all, size: 18),
                  label: Text(followUp.title),
                ),
                const SizedBox(width: 8),
              ],
            if (batch != null &&
                !batch.isRunning &&
                batch.hasPatch) ...<Widget>[
              FilledButton.tonal(
                onPressed: _submitting
                    ? null
                    : () => _guarded(
                        () => ref
                            .read(pluginAppsProvider.notifier)
                            .applyPatch(batch),
                      ),
                child: const Text('Aceitar sugestão'),
              ),
              const SizedBox(width: 8),
            ],
            FilledButton(
              onPressed: () => Navigator.of(context).pop(),
              child: const Text('Fechar'),
            ),
          ],
        ),
      ],
    );
  }
}

/// O que um botão pronto vai mudar ("Desativar rede": "Rede ligada: Não").
class _DirectSummary extends StatelessWidget {
  const _DirectSummary({required this.schema, required this.values});

  final Map<String, dynamic>? schema;
  final Map<String, dynamic> values;

  @override
  Widget build(BuildContext context) {
    final lines = describePluginValues(schema, values);
    return Padding(
      padding: const EdgeInsets.only(bottom: 12),
      child: NestedPanel(
        tone: SemanticTone.plugin,
        child: Column(
          children: <Widget>[
            for (final line in lines)
              KeyValueRow(label: line.label, value: line.value),
          ],
        ),
      ),
    );
  }
}

/// Os valores de hoje nos equipamentos marcados, para o operador decidir o
/// que muda (ex.: o canal e a largura de cada rádio).
class _CurrentValues extends StatelessWidget {
  const _CurrentValues({
    required this.schema,
    required this.current,
    required this.members,
    required this.selected,
  });

  final Map<String, dynamic>? schema;
  final Map<int, Map<String, dynamic>> current;
  final List<FleetMember> members;
  final Set<int> selected;

  @override
  Widget build(BuildContext context) {
    final shown = members
        .where((member) => selected.contains(member.deviceId))
        .where((member) => current[member.deviceId] != null)
        .toList(growable: false);
    if (shown.isEmpty) return const SizedBox.shrink();
    return Padding(
      padding: const EdgeInsets.only(bottom: 12),
      child: NestedPanel(
        tone: SemanticTone.info,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: <Widget>[
            Text(
              'Como está hoje',
              style: context.textTheme.titleSmall?.copyWith(
                fontWeight: FontWeight.w700,
              ),
            ),
            const SizedBox(height: 6),
            for (final member in shown) ...<Widget>[
              Text(
                member.deviceName,
                style: context.textTheme.bodyMedium?.copyWith(
                  fontWeight: FontWeight.w700,
                ),
              ),
              Text(
                describePluginValues(
                  schema,
                  current[member.deviceId]!,
                ).map((line) => '${line.label}: ${line.value}').join(' · '),
                style: context.textTheme.bodySmall?.copyWith(
                  color: context.colorScheme.onSurface,
                ),
              ),
              const SizedBox(height: 6),
            ],
          ],
        ),
      ),
    );
  }
}
