import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/utils/external_link.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/ai/models/ai_models.dart';
import 'package:netmonitor_app/features/ai/providers/ai_providers.dart';
import 'package:netmonitor_app/features/ai/widgets/ai_secret_key_field.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

const String _googleKeysUrl = 'https://aistudio.google.com/apikey';

/// Google Gemini em dois passos: conectar a chave e escolher o modelo. A chave
/// é conferida na hora, antes de salvar, e a lista vem da própria conta.
class AiGoogleProviderPanel extends ConsumerWidget {
  const AiGoogleProviderPanel({
    super.key,
    required this.keyController,
    required this.keyStored,
    required this.keyUnreadable,
    required this.model,
    required this.onRemoveKey,
    required this.onModelSelected,
    required this.onBrowseAll,
  });

  final TextEditingController keyController;
  final bool keyStored;
  final bool keyUnreadable;
  final String model;
  final VoidCallback onRemoveKey;
  final ValueChanged<String> onModelSelected;

  /// Abre o catálogo completo da conta.
  final VoidCallback onBrowseAll;

  Future<void> _connect(WidgetRef ref) async {
    final catalog = await ref
        .read(aiSettingsProvider.notifier)
        .loadGoogleModels(apiKey: keyController.text);
    if (!ref.context.mounted || !catalog.isOnline || catalog.models.isEmpty) {
      return;
    }
    // A conta pode não ter o modelo que estava escolhido.
    if (!catalog.models.any((m) => m.id == model)) {
      onModelSelected(catalog.models.first.id);
    }
  }

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final state = ref.watch(aiSettingsProvider);
    final catalog = state.googleCatalog;
    final models = catalog?.models ?? const <AiProviderModelItem>[];
    final titleStyle = context.textTheme.titleSmall?.copyWith(
      fontWeight: FontWeight.w700,
    );

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        Text('1. Conecte sua conta do Google', style: titleStyle),
        const SizedBox(height: 4),
        const Text(
          'Crie uma chave no Google AI Studio (é gratuito) e cole aqui.',
        ),
        Align(
          alignment: Alignment.centerLeft,
          child: TextButton.icon(
            onPressed: () => openExternalUrl(_googleKeysUrl),
            icon: const Icon(Icons.open_in_new, size: 17),
            label: const Text('Criar chave no Google AI Studio'),
          ),
        ),
        const SizedBox(height: 4),
        AiSecretKeyField(
          controller: keyController,
          label: 'Chave de API do Google',
          stored: keyStored,
          unreadable: keyUnreadable,
          onRemove: onRemoveKey,
        ),
        const SizedBox(height: 8),
        ListenableBuilder(
          listenable: keyController,
          builder: (context, _) {
            final typed = keyController.text.trim().isNotEmpty;
            final canConnect =
                !state.checkingGoogleKey &&
                (typed || (keyStored && !keyUnreadable));
            return Align(
              alignment: Alignment.centerRight,
              child: FilledButton.tonalIcon(
                onPressed: canConnect ? () => _connect(ref) : null,
                icon: state.checkingGoogleKey
                    ? const SizedBox(
                        width: 16,
                        height: 16,
                        child: CircularProgressIndicator(strokeWidth: 2),
                      )
                    : const Icon(Icons.link, size: 18),
                label: Text(
                  state.checkingGoogleKey
                      ? 'Conferindo...'
                      : typed || !keyStored
                      ? 'Conectar'
                      : 'Atualizar modelos',
                ),
              ),
            );
          },
        ),
        if (catalog != null && catalog.isOnline) ...<Widget>[
          const SizedBox(height: 8),
          NestedPanel(
            tone: SemanticTone.success,
            child: Text(
              'Chave aceita: ${countNoun(models.length, 'modelo disponível', 'modelos disponíveis')}. '
              'Escolha um e toque em Salvar.',
            ),
          ),
        ] else if (keyStored || keyController.text.trim().isNotEmpty)
          if (catalog?.errorMessage case final String message) ...<Widget>[
            const SizedBox(height: 8),
            NestedPanel(tone: SemanticTone.error, child: Text(message)),
          ],
        const SizedBox(height: 16),
        Text('2. Escolha o modelo', style: titleStyle),
        const SizedBox(height: 8),
        for (final option in _options(catalog)) ...<Widget>[
          ChoiceCard(
            title: option.name,
            subtitle: <String>[
              if (option.description?.isNotEmpty ?? false) option.description!,
              option.id,
              if (option.contextLength != null)
                'contexto de ${formatContextWindow(option.contextLength)}',
            ].join(' · '),
            icon: Icons.auto_awesome_outlined,
            tone: SemanticTone.ai,
            selected: option.id == model,
            badge: option.isFree ? 'Tem uso gratuito' : null,
            onTap: () => onModelSelected(option.id),
          ),
          const SizedBox(height: 8),
        ],
        if (catalog != null && catalog.isOnline)
          Align(
            alignment: Alignment.centerLeft,
            child: TextButton.icon(
              onPressed: onBrowseAll,
              icon: const Icon(Icons.search, size: 18),
              label: Text('Ver todos os modelos (${models.length})'),
            ),
          ),
        const NestedPanel(
          tone: SemanticTone.info,
          child: Text(
            'As perguntas e os dados que o Assistente consulta vão para o '
            'Google. No uso gratuito, o Google pode usá-los para melhorar os '
            'produtos dele; no plano pago, não.',
          ),
        ),
      ],
    );
  }

  /// Os recomendados e, se for outro, o modelo em uso.
  List<AiProviderModelItem> _options(AiProviderModelsCatalog? catalog) {
    final recommended =
        catalog?.recommendedModels ?? const <AiProviderModelItem>[];
    if (recommended.any((m) => m.id == model)) return recommended;
    final current = catalog?.models.where((m) => m.id == model).firstOrNull;
    return <AiProviderModelItem>[
      current ?? AiProviderModelItem(id: model, name: model),
      ...recommended,
    ];
  }
}
