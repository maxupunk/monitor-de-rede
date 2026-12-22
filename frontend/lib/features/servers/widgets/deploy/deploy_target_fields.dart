import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/servers/models/database_models.dart';
import 'package:netmonitor_app/features/servers/models/deploy_models.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';

/// O alvo em edição — o do assistente (novo) ou um já gravado. O backend
/// substitui o alvo inteiro: o que a tela não mostra volta como estava.
class DeployTargetDraft {
  DeployTargetDraft({String project = '', this.probeId})
    : name = TextEditingController(text: 'Produção'),
      project = TextEditingController(text: project),
      reference = TextEditingController(text: 'main'),
      windowStart = TextEditingController(),
      windowEnd = TextEditingController(),
      _waitTimeoutSecs = 180,
      _keepImages = 3,
      _position = 0,
      _requireProvenance = false;

  DeployTargetDraft.of(DeployTargetView target)
    : name = TextEditingController(text: target.name),
      project = TextEditingController(text: target.project),
      reference = TextEditingController(text: target.reference),
      windowStart = TextEditingController(text: target.windowStart),
      windowEnd = TextEditingController(text: target.windowEnd),
      probeId = target.agent?.id,
      requiresApproval = target.requiresApproval,
      autoRollback = target.autoRollback,
      backupConnectionId = target.backupConnectionId,
      vulnerabilityPolicy = target.vulnerabilityPolicy,
      enabled = target.enabled,
      _waitTimeoutSecs = target.waitTimeoutSecs,
      _keepImages = target.keepImages,
      _position = target.position,
      _requireProvenance = target.requireProvenance;

  final TextEditingController name;
  final TextEditingController project;
  final TextEditingController reference;
  final TextEditingController windowStart;
  final TextEditingController windowEnd;
  int? probeId;
  bool requiresApproval = false;
  bool autoRollback = true;
  int? backupConnectionId;
  String vulnerabilityPolicy = 'block_critical';
  bool enabled = true;

  final int _waitTimeoutSecs;
  final int _keepImages;
  final int _position;
  final bool _requireProvenance;

  DeployTargetInput toInput({required int probeId}) => DeployTargetInput(
    name: name.text.trim(),
    probeId: probeId,
    project: project.text.trim(),
    reference: reference.text.trim(),
    requiresApproval: requiresApproval,
    windowStart: windowStart.text.trim(),
    windowEnd: windowEnd.text.trim(),
    backupConnectionId: backupConnectionId,
    waitTimeoutSecs: _waitTimeoutSecs,
    autoRollback: autoRollback,
    keepImages: _keepImages,
    enabled: enabled,
    position: _position,
    vulnerabilityPolicy: vulnerabilityPolicy,
    requireProvenance: _requireProvenance,
  );

  void dispose() {
    name.dispose();
    project.dispose();
    reference.dispose();
    windowStart.dispose();
    windowEnd.dispose();
  }
}

/// Os campos de um alvo de deploy: servidor, projeto, branch, aprovação,
/// janela, backup e política de vulnerabilidades.
class DeployTargetFields extends StatelessWidget {
  const DeployTargetFields({
    super.key,
    required this.draft,
    required this.agents,
    required this.databases,
    required this.showVulnerabilityPolicy,
    required this.onChanged,
    this.branches = const <String>[],
    this.currentBackupName,
    this.onPlacementChanged,
    this.onProjectSubmitted,
    this.onReferenceEdited,
  });

  final DeployTargetDraft draft;
  final List<DeployAgentView> agents;
  final List<DatabaseConnectionResponse> databases;

  /// Só quando o NetMonitor compila: a central não analisa a imagem do CI.
  final bool showVulnerabilityPolicy;

  /// Um valor do [draft] mudou: redesenhar.
  final VoidCallback onChanged;
  final List<String> branches;

  /// O nome da conexão de backup gravada, para enquanto a lista não chega.
  final String? currentBackupName;

  /// Servidor ou projeto mudou: a conferência anterior não vale mais.
  final VoidCallback? onPlacementChanged;
  final VoidCallback? onProjectSubmitted;
  final VoidCallback? onReferenceEdited;

  @override
  Widget build(BuildContext context) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        TextField(
          controller: draft.name,
          decoration: const InputDecoration(
            labelText: 'Nome do alvo (ex.: Produção, Homologação)',
          ),
        ),
        const SizedBox(height: 10),
        _serverField(),
        const SizedBox(height: 10),
        ResponsiveFieldRow(
          breakpoint: 480,
          spacing: 8,
          runSpacing: 10,
          children: <Widget>[
            TextField(
              controller: draft.project,
              onChanged: (_) {
                onPlacementChanged?.call();
                onChanged();
              },
              decoration: const InputDecoration(
                labelText: 'Projeto Docker Compose',
                hintText: 'ex.: minha-app',
              ),
              onEditingComplete: onProjectSubmitted,
            ),
            TextField(
              controller: draft.reference,
              onChanged: (_) {
                onReferenceEdited?.call();
                onChanged();
              },
              decoration: const InputDecoration(
                labelText: 'Branch ou tag',
                hintText: 'main ou v*',
              ),
            ),
          ],
        ),
        if (branches.isNotEmpty) ...<Widget>[
          const SizedBox(height: 8),
          Wrap(
            spacing: 6,
            runSpacing: 6,
            children: branches
                .take(8)
                .map(
                  (branch) => ChoiceChip(
                    visualDensity: VisualDensity.compact,
                    selected: draft.reference.text.trim() == branch,
                    label: Text(branch),
                    onSelected: (_) {
                      draft.reference.text = branch;
                      onReferenceEdited?.call();
                      onChanged();
                    },
                  ),
                )
                .toList(growable: false),
          ),
        ],
        const SizedBox(height: 10),
        SwitchListTile(
          contentPadding: EdgeInsets.zero,
          value: draft.requiresApproval,
          title: const Text('Exigir aprovação antes de publicar'),
          onChanged: (value) {
            draft.requiresApproval = value;
            onChanged();
          },
        ),
        SwitchListTile(
          contentPadding: EdgeInsets.zero,
          value: draft.autoRollback,
          title: const Text('Rollback automático se falhar saúde'),
          onChanged: (value) {
            draft.autoRollback = value;
            onChanged();
          },
        ),
        ResponsiveFieldRow(
          breakpoint: 480,
          spacing: 8,
          runSpacing: 10,
          children: <Widget>[
            TextField(
              controller: draft.windowStart,
              decoration: const InputDecoration(
                labelText: 'Janela início (HH:MM)',
                hintText: '23:00',
              ),
            ),
            TextField(
              controller: draft.windowEnd,
              decoration: const InputDecoration(
                labelText: 'Janela fim (HH:MM)',
                hintText: '05:00',
              ),
            ),
          ],
        ),
        const SizedBox(height: 10),
        _backupField(),
        if (showVulnerabilityPolicy) ...<Widget>[
          const SizedBox(height: 10),
          _vulnerabilityField(),
        ],
      ],
    );
  }

  Widget _serverField() {
    final safeValue = agents.any((a) => a.id == draft.probeId)
        ? draft.probeId
        : null;
    return AppDropdownFormField<int?>(
      key: ValueKey<int?>(safeValue),
      initialValue: safeValue,
      decoration: const InputDecoration(
        labelText: 'Servidor alvo (permissão deploy)',
      ),
      items: agents
          .map(
            (a) => DropdownMenuItem<int?>(
              value: a.id,
              enabled: a.allowsDeploy,
              child: Text(
                '${a.name}${!a.allowsDeploy ? ' (sem permissão deploy)' : (!a.connected ? ' (offline)' : '')}',
                overflow: TextOverflow.ellipsis,
              ),
            ),
          )
          .toList(growable: false),
      onChanged: (value) {
        draft.probeId = value;
        onPlacementChanged?.call();
        onChanged();
        onProjectSubmitted?.call();
      },
    );
  }

  Widget _backupField() {
    final selected = draft.backupConnectionId;
    final listed = databases.any((c) => c.id == selected);
    return AppDropdownFormField<int?>(
      key: ValueKey<(int?, bool)>((selected, listed)),
      initialValue: selected,
      decoration: const InputDecoration(
        labelText: 'Backup de banco pré-deploy (opcional)',
      ),
      items: <DropdownMenuItem<int?>>[
        const DropdownMenuItem<int?>(
          value: null,
          child: Text('Nenhum', overflow: TextOverflow.ellipsis),
        ),
        if (selected != null && !listed)
          DropdownMenuItem<int?>(
            value: selected,
            child: Text(
              currentBackupName ?? 'Conexão #$selected',
              overflow: TextOverflow.ellipsis,
            ),
          ),
        ...databases.map(
          (c) => DropdownMenuItem<int?>(
            value: c.id,
            enabled: c.storageDestinationId != null,
            child: Text(
              '${c.name}${c.storageDestinationId == null ? ' (sem destino de backup)' : ''}',
              overflow: TextOverflow.ellipsis,
            ),
          ),
        ),
      ],
      onChanged: (value) {
        draft.backupConnectionId = value;
        onChanged();
      },
    );
  }

  Widget _vulnerabilityField() {
    const labels = <String, String>{
      'block_critical': 'Bloquear crítica',
      'block_high': 'Bloquear alta ou crítica',
      'warn': 'Só avisar',
    };
    return AppDropdownFormField<String>(
      initialValue: labels.containsKey(draft.vulnerabilityPolicy)
          ? draft.vulnerabilityPolicy
          : 'warn',
      decoration: const InputDecoration(
        labelText: 'Política de vulnerabilidades',
      ),
      items: labels.entries
          .map(
            (entry) => DropdownMenuItem<String>(
              value: entry.key,
              child: Text(entry.value, overflow: TextOverflow.ellipsis),
            ),
          )
          .toList(growable: false),
      onChanged: (value) {
        if (value == null) return;
        draft.vulnerabilityPolicy = value;
        onChanged();
      },
    );
  }
}
