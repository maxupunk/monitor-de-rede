import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/features/servers/utils/ci_runner_presentation.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Editor reutilizável de rótulos customizados de um pool de runners,
/// unificando validação de rótulos reservados, chips automáticos e sugestões
/// rápidas para Windows nativo (DRY entre assistente e edição de pool).
class RunnerLabelsEditor extends StatefulWidget {
  const RunnerLabelsEditor({
    super.key,
    required this.labels,
    required this.isNative,
    required this.onChanged,
    this.inputLabel = 'Rótulos customizados',
    this.maxLabels = 10,
  });

  final List<String> labels;
  final bool isNative;
  final ValueChanged<List<String>> onChanged;
  final String inputLabel;
  final int maxLabels;

  @override
  State<RunnerLabelsEditor> createState() => _RunnerLabelsEditorState();
}

class _RunnerLabelsEditorState extends State<RunnerLabelsEditor> {
  final TextEditingController _labelCtrl = TextEditingController();
  String? _labelError;

  @override
  void didUpdateWidget(covariant RunnerLabelsEditor oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.isNative != widget.isNative && _labelError != null) {
      _labelError = null;
    }
  }

  @override
  void dispose() {
    _labelCtrl.dispose();
    super.dispose();
  }

  void _addLabel() {
    final label = _labelCtrl.text.trim();
    final validationError = validateRunnerLabel(label, native: widget.isNative);
    if (validationError != null) {
      setState(() => _labelError = validationError);
      return;
    }
    if (widget.labels.length >= widget.maxLabels) {
      setState(
        () => _labelError =
            'Máximo de ${widget.maxLabels} rótulos customizados por pool.',
      );
      return;
    }
    if (widget.labels.any((l) => l.toLowerCase() == label.toLowerCase())) {
      _labelCtrl.clear();
      if (_labelError != null) setState(() => _labelError = null);
      return;
    }
    _labelCtrl.clear();
    setState(() => _labelError = null);
    widget.onChanged(<String>[...widget.labels, label]);
  }

  void _removeLabel(String label) {
    setState(() => _labelError = null);
    widget.onChanged(
      widget.labels.where((item) => item != label).toList(growable: false),
    );
  }

  void _toggleQuickLabel(String label) {
    setState(() => _labelError = null);
    final idx = widget.labels.indexWhere(
      (l) => l.toLowerCase() == label.toLowerCase(),
    );
    if (idx >= 0) {
      final next = List<String>.from(widget.labels)..removeAt(idx);
      widget.onChanged(next);
    } else if (widget.labels.length < widget.maxLabels) {
      widget.onChanged(<String>[...widget.labels, label]);
    } else {
      setState(
        () => _labelError =
            'Máximo de ${widget.maxLabels} rótulos customizados por pool.',
      );
    }
  }

  @override
  Widget build(BuildContext context) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        Row(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: <Widget>[
            Expanded(
              child: TextField(
                controller: _labelCtrl,
                decoration: InputDecoration(
                  labelText: widget.inputLabel,
                  hintText: widget.isNative
                      ? 'Ex.: flutter, x64, msvc'
                      : 'Ex.: linux-x64, rust',
                  errorText: _labelError,
                  errorMaxLines: 3,
                ),
                onChanged: (_) {
                  if (_labelError != null) setState(() => _labelError = null);
                },
                onSubmitted: (_) => _addLabel(),
              ),
            ),
            const SizedBox(width: 8),
            Padding(
              padding: const EdgeInsets.only(top: 6),
              child: OutlinedButton(
                onPressed: _addLabel,
                child: const Text('Adicionar'),
              ),
            ),
          ],
        ),
        const SizedBox(height: 8),
        Wrap(
          spacing: 6,
          runSpacing: 6,
          children: <Widget>[
            const SemanticChip(
              label: 'self-hosted',
              tone: SemanticTone.secondary,
              compact: true,
            ),
            const SemanticChip(
              label: 'netmonitor',
              tone: SemanticTone.secondary,
              compact: true,
            ),
            if (widget.isNative)
              const SemanticChip(
                label: 'windows',
                tone: SemanticTone.info,
                icon: Icons.window_outlined,
                compact: true,
              ),
            for (final label in widget.labels)
              InputChip(
                label: Text(label),
                onDeleted: () => _removeLabel(label),
              ),
          ],
        ),
        if (widget.isNative) ...<Widget>[
          const SizedBox(height: 8),
          Text(
            'Os rótulos self-hosted, netmonitor e windows já são aplicados automaticamente. Sugestões rápidas:',
            style: context.textTheme.bodySmall?.copyWith(
              color: context.colorScheme.onSurfaceVariant,
            ),
          ),
          const SizedBox(height: 6),
          Wrap(
            spacing: 6,
            runSpacing: 6,
            children: kWindowsQuickRunnerLabels
                .map((quickLabel) {
                  final selected = widget.labels.any(
                    (l) => l.toLowerCase() == quickLabel.toLowerCase(),
                  );
                  return FilterChip(
                    selected: selected,
                    label: Text(quickLabel),
                    onSelected: (_) => _toggleQuickLabel(quickLabel),
                  );
                })
                .toList(growable: false),
          ),
        ],
      ],
    );
  }
}
