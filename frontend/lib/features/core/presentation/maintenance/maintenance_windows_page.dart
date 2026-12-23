import 'dart:math' as math;

import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/utils/form_validators.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/core/models/operations_models.dart';
import 'package:netmonitor_app/features/core/presentation/alerts/alert_presentation.dart';
import 'package:netmonitor_app/features/core/providers/maintenance_windows_provider.dart';
import 'package:netmonitor_app/features/core/providers/monitors_provider.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Gestão de Janelas de Manutenção (paridade com `MaintenanceWindowsPage.vue`, ZERO polling).
class MaintenanceWindowsPage extends ConsumerStatefulWidget {
  const MaintenanceWindowsPage({super.key});

  @override
  ConsumerState<MaintenanceWindowsPage> createState() =>
      _MaintenanceWindowsPageState();
}

class _MaintenanceWindowsPageState
    extends ConsumerState<MaintenanceWindowsPage> {
  final TextEditingController _searchCtrl = TextEditingController();
  String _statusFilter = 'all';

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      ref.read(maintenanceWindowsProvider.notifier).fetchWindows();
      ref.read(monitorsProvider.notifier).fetchReferenceCatalogs();
    });
  }

  @override
  void dispose() {
    _searchCtrl.dispose();
    super.dispose();
  }

  String _scopeOf(MonitorsState refs, MaintenanceWindow window) =>
      describeScope(refs, siteId: window.siteId, deviceId: window.deviceId);

  Future<void> _openForm([MaintenanceWindow? existing]) async {
    await showAdaptiveFormSheet<void>(
      context: context,
      title: existing == null
          ? 'Nova janela de manutenção'
          : 'Editar janela de manutenção',
      subtitle:
          'Os avisos do escopo escolhido não são enviados no período. Os '
          'alertas continuam aparecendo na Central de Alertas.',
      maxWidth: 600,
      builder: (_) => _MaintenanceWindowFormSheetBody(existing: existing),
    );
  }

  void _clearFilters() => setState(() {
    _statusFilter = 'all';
    _searchCtrl.clear();
  });

  Future<void> _delete(MaintenanceWindow window, String scope) async {
    final active = window.statusAt(DateTime.now()) == 'active';
    final confirmed = await showConfirmActionDialog(
      context: context,
      title: 'Excluir janela?',
      message: active
          ? 'A janela "${window.name}" está em curso. Os avisos de $scope '
                'voltam a ser enviados agora.'
          : 'A janela "${window.name}" será removida.',
      confirmLabel: 'Excluir',
    );
    if (!confirmed || !mounted) return;
    final deleted = await ref
        .read(maintenanceWindowsProvider.notifier)
        .deleteWindow(window.id);
    if (!mounted) return;
    ScaffoldMessenger.of(context).showSnackBar(
      SnackBar(
        content: Text(
          deleted
              ? 'Janela "${window.name}" excluída.'
              : (ref.read(maintenanceWindowsProvider).error ??
                    'Erro ao excluir janela de manutenção.'),
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final state = ref.watch(maintenanceWindowsProvider);
    final refs = ref.watch(monitorsProvider);
    final auth = ref.watch(authProvider);
    final now = DateTime.now();
    final q = _searchCtrl.text.trim().toLowerCase();

    final filtered = state.windows
        .where((w) {
          final st = w.statusAt(now);
          if (_statusFilter != 'all' && st != _statusFilter) return false;
          if (q.isNotEmpty) {
            final match =
                w.name.toLowerCase().contains(q) ||
                _scopeOf(refs, w).toLowerCase().contains(q) ||
                (w.description?.toLowerCase().contains(q) ?? false);
            if (!match) return false;
          }
          return true;
        })
        .toList(growable: false);

    return LayoutBuilder(
      builder: (context, constraints) {
        final isCompact = constraints.maxWidth < 680;
        final scheme = context.colorScheme;

        return RefreshIndicator(
          onRefresh: () =>
              ref.read(maintenanceWindowsProvider.notifier).fetchWindows(),
          child: ListView(
            children: <Widget>[
              if (isCompact)
                Row(
                  children: <Widget>[
                    Expanded(
                      child: Text(
                        'Janelas de Manutenção',
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: context.textTheme.headlineSmall?.copyWith(
                          fontWeight: FontWeight.w800,
                          color: scheme.onSurface,
                        ),
                      ),
                    ),
                    if (auth.canWrite) ...<Widget>[
                      const SizedBox(width: 8),
                      FilledButton.icon(
                        style: FilledButton.styleFrom(
                          visualDensity: VisualDensity.compact,
                          padding: const EdgeInsets.symmetric(
                            horizontal: 12,
                            vertical: 8,
                          ),
                        ),
                        onPressed: () => _openForm(),
                        icon: const Icon(Icons.add, size: 18),
                        label: const Text('Nova'),
                      ),
                    ],
                  ],
                )
              else
                Wrap(
                  spacing: 12,
                  runSpacing: 10,
                  alignment: WrapAlignment.spaceBetween,
                  crossAxisAlignment: WrapCrossAlignment.center,
                  children: <Widget>[
                    Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: <Widget>[
                        Text(
                          'Janelas de Manutenção',
                          style: context.textTheme.headlineSmall?.copyWith(
                            fontWeight: FontWeight.w800,
                            color: scheme.onSurface,
                          ),
                        ),
                        const SizedBox(height: 2),
                        Text(
                          'Programe paradas sem receber aviso do que você já espera',
                          style: context.textTheme.bodyMedium?.copyWith(
                            color: scheme.onSurfaceVariant,
                          ),
                        ),
                      ],
                    ),
                    if (auth.canWrite)
                      FilledButton.icon(
                        onPressed: () => _openForm(),
                        icon: const Icon(Icons.add, size: 18),
                        label: const Text('Nova janela'),
                      ),
                  ],
                ),
              const SizedBox(height: 10),
              UnifiedFilterBar(
                searchController: _searchCtrl,
                searchHint: 'Buscar janela...',
                onSearchChanged: (_) => setState(() {}),
                quickChips: <Widget>[
                  for (final (v, label) in const <(String, String)>[
                    ('all', 'Todas'),
                    ('active', 'Ativas agora'),
                    ('scheduled', 'Agendadas'),
                    ('ended', 'Encerradas'),
                  ])
                    FilterChip(
                      visualDensity: VisualDensity.compact,
                      materialTapTargetSize: MaterialTapTargetSize.shrinkWrap,
                      selected: _statusFilter == v,
                      label: Text(label),
                      onSelected: (_) => setState(() => _statusFilter = v),
                    ),
                ],
              ),
              const SizedBox(height: 14),
              if (state.listError != null && state.loaded) ...<Widget>[
                InlineErrorPanel(
                  message:
                      'A lista pode estar desatualizada. '
                      '${state.listError}',
                  onRetry: () => ref
                      .read(maintenanceWindowsProvider.notifier)
                      .fetchWindows(),
                ),
                const SizedBox(height: 10),
              ],
              if (!state.loaded && state.listError == null)
                const LoadingStateView(
                  message: 'Carregando janelas de manutenção...',
                )
              else if (state.listError != null && !state.loaded)
                ErrorStateView(
                  message: state.listError!,
                  onRetry: () => ref
                      .read(maintenanceWindowsProvider.notifier)
                      .fetchWindows(),
                )
              else if (filtered.isEmpty && state.windows.isNotEmpty)
                EmptyStateView(
                  title: 'Nada encontrado',
                  description: 'Nenhuma janela combina com o filtro.',
                  icon: Icons.filter_alt_off_outlined,
                  action: OutlinedButton(
                    onPressed: _clearFilters,
                    child: const Text('Limpar filtros'),
                  ),
                )
              else if (filtered.isEmpty)
                EmptyStateView(
                  title: 'Nenhuma janela de manutenção',
                  description:
                      'Crie uma janela para não receber avisos durante intervenções programadas.',
                  icon: Icons.build_circle_outlined,
                  action: auth.canWrite
                      ? FilledButton.icon(
                          onPressed: () => _openForm(),
                          icon: const Icon(Icons.add),
                          label: const Text('Nova janela'),
                        )
                      : null,
                )
              else
                for (final w in filtered) ...<Widget>[
                  Builder(
                    builder: (context) {
                      final st = w.statusAt(now);
                      final (String stLabel, SemanticTone tone) = switch (st) {
                        'active' => ('Ativa agora', SemanticTone.warning),
                        'scheduled' => ('Agendada', SemanticTone.info),
                        _ => ('Encerrada', SemanticTone.secondary),
                      };
                      final scopeLabel = _scopeOf(refs, w);

                      return SectionCard(
                        title: w.name,
                        subtitle:
                            '${formatDateTime(w.startsAt)} até ${formatDateTime(w.endsAt)} (${formatTimeSpan(w.startsAt, w.endsAt)})',
                        icon: Icons.build_circle_outlined,
                        iconTone: tone,
                        trailing: SemanticChip(
                          label: stLabel,
                          tone: tone,
                          compact: true,
                        ),
                        child: Column(
                          crossAxisAlignment: CrossAxisAlignment.stretch,
                          children: <Widget>[
                            if (w.description != null &&
                                w.description!.isNotEmpty) ...<Widget>[
                              Text(w.description!),
                              const SizedBox(height: 8),
                            ],
                            Align(
                              alignment: Alignment.centerLeft,
                              child: SemanticChip(
                                label: 'Escopo: $scopeLabel',
                                tone: SemanticTone.primary,
                                compact: true,
                              ),
                            ),
                            if (auth.canWrite) ...<Widget>[
                              const SizedBox(height: 10),
                              SymmetricalActionBar(
                                spacing: 8,
                                runSpacing: 8,
                                children: <Widget>[
                                  OutlinedButton.icon(
                                    onPressed: () => _openForm(w),
                                    icon: const Icon(
                                      Icons.edit_outlined,
                                      size: 18,
                                    ),
                                    label: const Text('Editar'),
                                  ),
                                  OutlinedButton.icon(
                                    onPressed: () => _delete(w, scopeLabel),
                                    icon: Icon(
                                      Icons.delete_outline,
                                      size: 18,
                                      color: context.colorScheme.error,
                                    ),
                                    label: Text(
                                      'Excluir',
                                      style: TextStyle(
                                        color: context.colorScheme.error,
                                      ),
                                    ),
                                  ),
                                ],
                              ),
                            ],
                          ],
                        ),
                      );
                    },
                  ),
                  const SizedBox(height: 10),
                ],
            ],
          ),
        );
      },
    );
  }
}

String _offsetLabel(DateTime at) {
  final minutes = at.timeZoneOffset.inMinutes;
  final sign = minutes < 0 ? '-' : '+';
  final rest = minutes.abs() % 60;
  return '$sign${minutes.abs() ~/ 60}'
      '${rest == 0 ? '' : ':${rest.toString().padLeft(2, '0')}'}';
}

class _MaintenanceWindowFormSheetBody extends ConsumerStatefulWidget {
  const _MaintenanceWindowFormSheetBody({this.existing});

  final MaintenanceWindow? existing;

  @override
  ConsumerState<_MaintenanceWindowFormSheetBody> createState() =>
      _MaintenanceWindowFormSheetBodyState();
}

class _MaintenanceWindowFormSheetBodyState
    extends ConsumerState<_MaintenanceWindowFormSheetBody> {
  final GlobalKey<FormState> _formKey = GlobalKey<FormState>();
  late final TextEditingController _nameCtrl;
  late final TextEditingController _descCtrl;
  late DateTime _startsAt;
  late DateTime _endsAt;
  late String _scope;
  int? _siteId;
  int? _deviceId;
  bool _saving = false;
  String? _error;

  @override
  void initState() {
    super.initState();
    final existing = widget.existing;
    _nameCtrl = TextEditingController(text: existing?.name ?? '');
    _descCtrl = TextEditingController(text: existing?.description ?? '');
    _startsAt = existing != null
        ? (parseDateOrNull(existing.startsAt) ?? DateTime.now())
        : DateTime.now().add(const Duration(minutes: 15));
    _endsAt = existing != null
        ? (parseDateOrNull(existing.endsAt) ??
              DateTime.now().add(const Duration(hours: 2)))
        : DateTime.now().add(const Duration(hours: 2));
    _scope = existing?.deviceId != null ? 'device' : 'site';
    _siteId = existing?.siteId;
    _deviceId = existing?.deviceId;
  }

  @override
  void dispose() {
    _nameCtrl.dispose();
    _descCtrl.dispose();
    super.dispose();
  }

  Future<DateTime?> _pickDateTime(BuildContext ctx, DateTime initial) async {
    final date = await showDatePicker(
      context: ctx,
      initialDate: initial,
      firstDate: DateTime(math.min(2024, initial.year)),
      lastDate: DateTime(math.max(DateTime.now().year, initial.year) + 10),
    );
    if (date == null || !ctx.mounted) return null;
    final time = await showTimePicker(
      context: ctx,
      initialTime: TimeOfDay.fromDateTime(initial),
    );
    if (time == null) return null;
    return DateTime(date.year, date.month, date.day, time.hour, time.minute);
  }

  /// O início leva o término junto: a duração combinada continua valendo.
  void _moveStart(DateTime picked) => setState(() {
    final duration = _endsAt.difference(_startsAt);
    _startsAt = picked;
    if (!duration.isNegative) _endsAt = picked.add(duration);
    _error = null;
  });

  Future<void> _save() async {
    if (_saving) return;
    if (!_formKey.currentState!.validate()) return;
    if (_scope == 'site' && _siteId == null) {
      setState(() => _error = 'Selecione o site para a janela de manutenção.');
      return;
    }
    if (_scope == 'device' && _deviceId == null) {
      setState(
        () => _error = 'Selecione o dispositivo para a janela de manutenção.',
      );
      return;
    }
    if (!_endsAt.isAfter(_startsAt)) {
      setState(() => _error = 'O término deve ser posterior ao início.');
      return;
    }
    if (widget.existing == null && !_endsAt.isAfter(DateTime.now())) {
      setState(() => _error = 'O término já passou: a janela não valeria.');
      return;
    }
    setState(() {
      _saving = true;
      _error = null;
    });
    final payload = <String, dynamic>{
      'name': _nameCtrl.text.trim(),
      'description': _descCtrl.text.trim().isEmpty
          ? null
          : _descCtrl.text.trim(),
      'siteId': _scope == 'site' ? _siteId : null,
      'deviceId': _scope == 'device' ? _deviceId : null,
      'startsAt': _startsAt.toUtc().toIso8601String(),
      'endsAt': _endsAt.toUtc().toIso8601String(),
    };
    final notifier = ref.read(maintenanceWindowsProvider.notifier);
    final existing = widget.existing;
    final ok = existing == null
        ? await notifier.createWindow(payload)
        : await notifier.updateWindow(existing.id, payload);
    if (!mounted) return;
    if (ok) {
      Navigator.of(context).pop();
    } else {
      setState(() {
        _saving = false;
        _error =
            ref.read(maintenanceWindowsProvider).error ??
            'Erro ao salvar janela de manutenção.';
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final monitorsState = ref.watch(monitorsProvider);

    return Form(
      key: _formKey,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: <Widget>[
          if (_error != null) ...<Widget>[
            NestedPanel(tone: SemanticTone.error, child: Text(_error!)),
            const SizedBox(height: 12),
          ],
          TextFormField(
            controller: _nameCtrl,
            decoration: const InputDecoration(labelText: 'Nome da janela'),
            validator: FormValidators.required('Informe um nome.'),
          ),
          const SizedBox(height: 12),
          TextFormField(
            controller: _descCtrl,
            maxLines: 2,
            decoration: const InputDecoration(
              labelText: 'Descrição (opcional)',
            ),
          ),
          const SizedBox(height: 12),
          SegmentedButton<String>(
            showSelectedIcon: false,
            style: const ButtonStyle(visualDensity: VisualDensity.compact),
            segments: const <ButtonSegment<String>>[
              ButtonSegment<String>(
                value: 'site',
                label: Text('Site', overflow: TextOverflow.ellipsis),
              ),
              ButtonSegment<String>(
                value: 'device',
                label: Text('Dispositivo', overflow: TextOverflow.ellipsis),
              ),
            ],
            selected: <String>{_scope},
            onSelectionChanged: (s) => setState(() {
              _scope = s.first;
              _error = null;
              if (_scope != 'site') _siteId = null;
              if (_scope != 'device') _deviceId = null;
            }),
          ),
          if (_scope == 'site') ...<Widget>[
            const SizedBox(height: 12),
            AppDropdownFormField<int?>(
              key: ValueKey<String>('sites-$_siteId'),
              initialValue: _siteId,
              decoration: const InputDecoration(labelText: 'Site'),
              items: <DropdownMenuItem<int?>>[
                const DropdownMenuItem<int?>(
                  value: null,
                  child: Text(
                    'Selecione o site',
                    overflow: TextOverflow.ellipsis,
                  ),
                ),
                if (_siteId != null &&
                    !monitorsState.sites.any((s) => s.id == _siteId))
                  DropdownMenuItem<int?>(
                    value: _siteId,
                    child: Text('Site #$_siteId'),
                  ),
                for (final s in monitorsState.sites)
                  DropdownMenuItem<int?>(
                    value: s.id,
                    child: Text(s.name, overflow: TextOverflow.ellipsis),
                  ),
              ],
              onChanged: (v) => setState(() => _siteId = v),
            ),
          ],
          if (_scope == 'device') ...<Widget>[
            const SizedBox(height: 12),
            AppDropdownFormField<int?>(
              key: ValueKey<String>('devices-$_deviceId'),
              initialValue: _deviceId,
              decoration: const InputDecoration(labelText: 'Dispositivo'),
              items: <DropdownMenuItem<int?>>[
                const DropdownMenuItem<int?>(
                  value: null,
                  child: Text(
                    'Selecione o dispositivo',
                    overflow: TextOverflow.ellipsis,
                  ),
                ),
                if (_deviceId != null &&
                    !monitorsState.devices.any((d) => d.id == _deviceId))
                  DropdownMenuItem<int?>(
                    value: _deviceId,
                    child: Text('Dispositivo #$_deviceId'),
                  ),
                for (final d in monitorsState.devices)
                  DropdownMenuItem<int?>(
                    value: d.id,
                    child: Text(d.name, overflow: TextOverflow.ellipsis),
                  ),
              ],
              onChanged: (v) => setState(() => _deviceId = v),
            ),
          ],
          const SizedBox(height: 12),
          ListTile(
            contentPadding: EdgeInsets.zero,
            leading: const Icon(Icons.schedule),
            title: const Text('Início'),
            subtitle: Text(formatDateTime(_startsAt)),
            trailing: TextButton(
              onPressed: () async {
                final picked = await _pickDateTime(context, _startsAt);
                if (picked != null && mounted) {
                  _moveStart(picked);
                }
              },
              child: const Text('Alterar'),
            ),
          ),
          ListTile(
            contentPadding: EdgeInsets.zero,
            leading: const Icon(Icons.event_available),
            title: const Text('Término'),
            subtitle: Text(formatDateTime(_endsAt)),
            trailing: TextButton(
              onPressed: () async {
                final picked = await _pickDateTime(context, _endsAt);
                if (picked != null && mounted) {
                  setState(() {
                    _endsAt = picked;
                    _error = null;
                  });
                }
              },
              child: const Text('Alterar'),
            ),
          ),
          Text(
            _endsAt.isAfter(_startsAt)
                ? 'Duração: ${formatTimeSpan(_startsAt, _endsAt)}. Horários '
                      'no fuso deste aparelho (UTC${_offsetLabel(_startsAt)}).'
                : 'O término precisa ser depois do início.',
            style: context.textTheme.bodySmall,
          ),
          const SizedBox(height: 8),
          NestedPanel(
            tone: SemanticTone.info,
            child: Text(
              _endsAt.isAfter(DateTime.now())
                  ? 'O que cair durante a janela não é avisado na hora. Se '
                        'continuar fora do ar quando ela terminar, o aviso é '
                        'enviado.'
                  : 'Esta janela já terminou e não segura mais nenhum aviso.',
            ),
          ),
          const SizedBox(height: 14),
          FilledButton.icon(
            onPressed: _saving ? null : _save,
            icon: _saving
                ? const SizedBox(
                    width: 18,
                    height: 18,
                    child: CircularProgressIndicator(strokeWidth: 2),
                  )
                : const Icon(Icons.save_outlined),
            label: Text(
              widget.existing == null ? 'Criar janela' : 'Salvar alterações',
            ),
          ),
        ],
      ),
    );
  }
}
