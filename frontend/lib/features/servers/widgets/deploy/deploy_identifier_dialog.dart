import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/features/servers/models/deploy_models.dart';
import 'package:netmonitor_app/features/servers/providers/deploys_provider.dart';
import 'package:netmonitor_app/features/servers/widgets/registry/registry_named_containers.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Troca o identificador da aplicação, que é o nome dela no Registry: mostra o
/// que muda e o que refazer antes de confirmar.
Future<void> showDeployIdentifierDialog(
  BuildContext context, {
  required DeployApplicationView application,
}) {
  return showAdaptiveFormSheet<void>(
    context: context,
    title: 'Trocar identificador · ${application.name}',
    subtitle: 'É o nome da aplicação no Registry: ${application.slug}/…',
    maxWidth: 640,
    builder: (_) => _DeployIdentifierBody(application: application),
  );
}

class _DeployIdentifierBody extends ConsumerStatefulWidget {
  const _DeployIdentifierBody({required this.application});

  final DeployApplicationView application;

  @override
  ConsumerState<_DeployIdentifierBody> createState() =>
      _DeployIdentifierBodyState();
}

class _DeployIdentifierBodyState extends ConsumerState<_DeployIdentifierBody> {
  late final TextEditingController _slugCtrl = TextEditingController(
    text: widget.application.slug,
  );
  DeployIdentifierChange? _change;
  bool _busy = false;
  String? _error;

  @override
  void dispose() {
    _slugCtrl.dispose();
    super.dispose();
  }

  String get _slug => _slugCtrl.text.trim().toLowerCase();

  bool get _canPreview =>
      !_busy && _slug.isNotEmpty && _slug != widget.application.slug;

  /// O que foi mostrado vale só para o texto que estava no campo.
  void _edited() => setState(() {
    _change = null;
    _error = null;
  });

  Future<void> _run(Future<void> Function() action, String fallback) async {
    setState(() {
      _busy = true;
      _error = null;
    });
    try {
      await action();
    } catch (err) {
      if (mounted) {
        setState(() => _error = describeError(err, fallback: fallback));
      }
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  Future<void> _preview() => _run(() async {
    final change = await ref
        .read(deploysProvider.notifier)
        .previewIdentifier(widget.application.id, _slug);
    if (mounted) setState(() => _change = change);
  }, 'Não foi possível conferir a troca.');

  Future<void> _apply(DeployIdentifierChange change) => _run(() async {
    final messenger = ScaffoldMessenger.of(context);
    await ref
        .read(deploysProvider.notifier)
        .changeIdentifier(widget.application.id, change.to);
    if (!mounted) return;
    Navigator.of(context).pop();
    messenger.showSnackBar(
      SnackBar(content: Text('Identificador trocado para "${change.to}".')),
    );
  }, 'Não foi possível trocar o identificador.');

  @override
  Widget build(BuildContext context) {
    final change = _change;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        TextField(
          controller: _slugCtrl,
          enabled: !_busy,
          autofocus: true,
          onChanged: (_) => _edited(),
          onSubmitted: (_) {
            if (_canPreview) _preview();
          },
          decoration: const InputDecoration(
            labelText: 'Novo identificador',
            helperText: 'Letras minúsculas, números, "-" e "_".',
          ),
        ),
        if (_error != null) ...<Widget>[
          const SizedBox(height: 12),
          NestedPanel(tone: SemanticTone.error, child: Text(_error!)),
        ],
        if (change != null) ...<Widget>[
          const SizedBox(height: 12),
          _ChangeSummary(change: change),
        ],
        const SizedBox(height: 16),
        Align(
          alignment: Alignment.centerRight,
          child: change == null
              ? FilledButton.icon(
                  onPressed: _canPreview ? _preview : null,
                  icon: const Icon(Icons.fact_check_outlined, size: 18),
                  label: Text(_busy ? 'Conferindo…' : 'Ver o que muda'),
                )
              : FilledButton.icon(
                  onPressed: _busy ? null : () => _apply(change),
                  icon: const Icon(Icons.drive_file_rename_outline, size: 18),
                  label: Text(_busy ? 'Trocando…' : 'Trocar identificador'),
                ),
        ),
      ],
    );
  }
}

class _ChangeSummary extends StatelessWidget {
  const _ChangeSummary({required this.change});

  final DeployIdentifierChange change;

  @override
  Widget build(BuildContext context) {
    final from = change.namespaceFrom;
    final to = change.namespaceTo;
    if (from == to) {
      return NestedPanel(
        tone: SemanticTone.info,
        child: Text(
          'Só o identificador muda. No Registry o nome continua "$to/", e não '
          'há nada para refazer.',
        ),
      );
    }
    final bold = context.textTheme.bodyMedium?.copyWith(
      fontWeight: FontWeight.w700,
    );
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        NestedPanel(
          tone: SemanticTone.info,
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: <Widget>[
              Text('O que muda no Registry', style: bold),
              const SizedBox(height: 4),
              if (change.repositories.isEmpty)
                const Text('Nenhuma imagem guardada ainda.')
              else
                for (final repository in change.repositories)
                  Text('• ${repository.from} → ${repository.to}'),
              const SizedBox(height: 8),
              const Text(
                'Versões, tags e camadas vão junto. Nada é baixado nem '
                'compilado de novo, os containers continuam no ar e os deploys '
                'seguem normais.',
              ),
            ],
          ),
        ),
        const SizedBox(height: 10),
        NestedPanel(
          tone: SemanticTone.warning,
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: <Widget>[
              Text('O que você precisa refazer', style: bold),
              const SizedBox(height: 4),
              Text(
                '• Scripts com docker push: enviar por "$from/" passa a ser '
                'recusado. Use "$to/".\n'
                '• Arquivos compose escritos à mão com "$from/": continuam '
                'baixando. Troque para "$to/" quando puder e depois libere o '
                'nome antigo em Registry.',
              ),
              const SizedBox(height: 8),
              RegistryNamedContainers(
                namespace: from,
                containers: change.containers,
                known: change.containersKnown,
              ),
            ],
          ),
        ),
      ],
    );
  }
}
