import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';
import 'package:netmonitor_app/features/ai/models/ai_models.dart';
import 'package:netmonitor_app/features/ai/providers/ai_providers.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';

/// Ações sobre conversas comuns à página do chat e ao painel lateral.

/// Avisa a falha de uma ação da IA. Nulo (deu certo) não mostra nada.
void showAiActionError(BuildContext context, String? error) {
  if (error == null || !context.mounted) return;
  ScaffoldMessenger.of(context).showSnackBar(SnackBar(content: Text(error)));
}

/// Abre a conversa; devolve se ela está na tela.
Future<bool> openAiConversation(
  BuildContext context,
  WidgetRef ref,
  String id,
) async {
  final error = await ref.read(aiChatProvider.notifier).openConversation(id);
  if (!context.mounted) return false;
  showAiActionError(context, error);
  return error == null;
}

Future<void> confirmDeleteAiConversation(
  BuildContext context,
  WidgetRef ref,
  AiConversationSummary conversation,
) async {
  final confirmed = await showConfirmActionDialog(
    context: context,
    title: 'Excluir conversa?',
    message:
        'A conversa "${conversation.title}" será removida permanentemente.',
    confirmLabel: 'Excluir',
  );
  if (!confirmed || !context.mounted) return;
  final error = await ref
      .read(aiChatProvider.notifier)
      .deleteConversation(conversation.id);
  if (context.mounted) showAiActionError(context, error);
}

/// Navega a partir do chat. No celular o painel cobre a tela: ele fecha antes,
/// senão o destino abriria escondido.
void goFromAiChat(BuildContext context, String location) {
  final scaffold = Scaffold.maybeOf(context);
  if (scaffold?.isEndDrawerOpen ?? false) scaffold!.closeEndDrawer();
  context.go(location);
}
