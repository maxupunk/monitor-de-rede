import 'package:flutter/rendering.dart' show ScrollDirection;
import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/features/ai/providers/ai_providers.dart';
import 'package:netmonitor_app/features/ai/utils/ai_chat_logic.dart';
import 'package:netmonitor_app/features/ai/widgets/ai_auto_accept_banner.dart';
import 'package:netmonitor_app/features/ai/widgets/ai_chat_blocked_notice.dart';
import 'package:netmonitor_app/features/ai/widgets/ai_chat_composer.dart';
import 'package:netmonitor_app/features/ai/widgets/ai_message_bubble.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Thread compartilhada entre `AiChatPage` (tela cheia) e `AiChatDrawer` (painel lateral).
class AiChatThread extends ConsumerStatefulWidget {
  const AiChatThread({
    super.key,
    this.compact = false,
    this.screenSuggestions = const <AiSuggestion>[],
  });

  final bool compact;
  final List<AiSuggestion> screenSuggestions;

  @override
  ConsumerState<AiChatThread> createState() => _AiChatThreadState();
}

class _AiChatThreadState extends ConsumerState<AiChatThread> {
  final _scrollCtrl = ScrollController();
  bool _pinnedToBottom = true;

  /// O dedo (ou a roda) está subindo: a resposta que chega não puxa de volta.
  bool _userScrollingUp = false;

  @override
  void initState() {
    super.initState();
    _scrollCtrl.addListener(_onScroll);
    _followEnd();
  }

  @override
  void dispose() {
    _scrollCtrl.removeListener(_onScroll);
    _scrollCtrl.dispose();
    super.dispose();
  }

  void _onScroll() {
    if (!_scrollCtrl.hasClients) return;
    final max = _scrollCtrl.position.maxScrollExtent;
    final current = _scrollCtrl.position.pixels;
    _setPinned(!_userScrollingUp && (max - current) < 64);
  }

  void _setPinned(bool pinned) {
    if (pinned != _pinnedToBottom) setState(() => _pinnedToBottom = pinned);
  }

  bool _onUserScroll(UserScrollNotification notification) {
    if (notification.depth != 0) return false;
    _userScrollingUp = notification.direction == ScrollDirection.forward;
    _onScroll();
    return false;
  }

  /// Leva ao fim depois do layout. A altura de uma lista longa é estimada:
  /// repete enquanto ela ainda muda, para não parar no meio da conversa.
  void _followEnd({int attempts = 5}) {
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted || !_pinnedToBottom || !_scrollCtrl.hasClients) return;
      final target = _scrollCtrl.position.maxScrollExtent;
      if (_scrollCtrl.position.pixels == target) return;
      _scrollCtrl.jumpTo(target);
      if (attempts > 1) _followEnd(attempts: attempts - 1);
    });
  }

  void _scrollToBottom() {
    if (!_scrollCtrl.hasClients) return;
    _scrollCtrl.animateTo(
      _scrollCtrl.position.maxScrollExtent,
      duration: const Duration(milliseconds: 220),
      curve: Curves.easeOut,
    );
  }

  @override
  Widget build(BuildContext context) {
    final chat = ref.watch(aiChatProvider);
    final suggestions = mergeSuggestions(
      widget.screenSuggestions,
      generalAiSuggestions,
      limit: widget.compact ? 4 : 6,
    );

    final saveError = ref.watch(
      aiConversationsProvider.select((state) => state.saveError),
    );
    final blocked = ref.watch(aiChatBlockedProvider) != null;
    final autoAccepting = chat.autoAccept?.active == true;

    // Acompanha a resposta se o usuário estiver no fim. Pergunta nova e troca
    // de conversa sempre levam ao fim.
    ref.listen<AiChatState>(aiChatProvider, (prev, next) {
      final switched = prev?.conversationKey != next.conversationKey;
      final asked = next.isStreaming && prev?.isStreaming != true;
      if (switched || asked) {
        _userScrollingUp = false;
        _setPinned(true);
      }
      if (_pinnedToBottom && !identical(prev?.messages, next.messages)) {
        _followEnd();
      }
    });

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        const AiChatBlockedNotice(),
        // Ligado, o modo automático fica sempre à vista, com o "Parar" à mão;
        // desligado, é só uma oferta no começo da conversa.
        if (autoAccepting)
          const Padding(
            padding: EdgeInsets.fromLTRB(16, 10, 16, 0),
            child: AiAutoAcceptBanner(),
          ),
        Expanded(
          child: Stack(
            children: <Widget>[
              if (chat.messages.isEmpty)
                ListView(
                  padding: const EdgeInsets.all(16),
                  children: <Widget>[
                    if (!autoAccepting) const AiAutoAcceptBanner(),
                    Center(
                      child: ConstrainedBox(
                        constraints: const BoxConstraints(maxWidth: 680),
                        child: Column(
                          children: <Widget>[
                            Container(
                              width: 56,
                              height: 56,
                              decoration: BoxDecoration(
                                color: context.semanticColors.aiContainer,
                                borderRadius: BorderRadius.circular(16),
                              ),
                              child: Icon(
                                Icons.smart_toy_outlined,
                                size: 30,
                                color: context.semanticColors.onAiContainer,
                              ),
                            ),
                            const SizedBox(height: 12),
                            Text(
                              'Como posso ajudar com a sua rede?',
                              textAlign: TextAlign.center,
                              style: context.textTheme.titleMedium?.copyWith(
                                fontWeight: FontWeight.w800,
                              ),
                            ),
                            const SizedBox(height: 4),
                            Text(
                              'Consulto alertas, métricas, logs, topologia, VPN e plugins com dados reais da sua central.',
                              textAlign: TextAlign.center,
                              style: context.textTheme.bodySmall?.copyWith(
                                color: context.colorScheme.onSurfaceVariant,
                              ),
                            ),
                            const SizedBox(height: 16),
                            ResponsiveGrid(
                              xs: 1,
                              sm: widget.compact ? 1 : 2,
                              md: widget.compact ? 1 : 2,
                              lg: widget.compact ? 1 : 2,
                              xl: widget.compact ? 1 : 2,
                              children: suggestions
                                  .map((item) {
                                    return ChoiceCard(
                                      title: item.title,
                                      subtitle: item.prompt,
                                      icon: item.icon,
                                      tone: item.tone,
                                      onTap: blocked
                                          ? null
                                          : () => ref
                                                .read(aiChatProvider.notifier)
                                                .sendMessage(item.prompt),
                                    );
                                  })
                                  .toList(growable: false),
                            ),
                          ],
                        ),
                      ),
                    ),
                  ],
                )
              else
                NotificationListener<UserScrollNotification>(
                  onNotification: _onUserScroll,
                  child: ListView.separated(
                    // Cada conversa tem a sua rolagem.
                    key: ValueKey<String>(chat.conversationKey),
                    controller: _scrollCtrl,
                    padding: const EdgeInsets.all(16),
                    itemCount: chat.messages.length + 1,
                    separatorBuilder: (_, _) => const SizedBox(height: 12),
                    itemBuilder: (context, index) {
                      if (index == 0) {
                        return autoAccepting
                            ? const SizedBox.shrink()
                            : const AiAutoAcceptBanner();
                      }
                      final msg = chat.messages[index - 1];
                      return AiMessageBubble(
                        message: msg,
                        isLatest: index == chat.messages.length,
                        isStreaming: chat.isStreaming,
                        onAnswerQuestion: (opt) =>
                            ref.read(aiChatProvider.notifier).sendMessage(opt),
                      );
                    },
                  ),
                ),
              if (!_pinnedToBottom && chat.messages.isNotEmpty)
                Positioned(
                  right: 16,
                  bottom: 12,
                  child: FloatingActionButton.small(
                    heroTag: 'ai-scroll-bottom-${widget.compact}',
                    tooltip: 'Ir para a mensagem mais recente',
                    onPressed: _scrollToBottom,
                    child: const Icon(Icons.arrow_downward),
                  ),
                ),
            ],
          ),
        ),
        if (saveError != null)
          Padding(
            padding: const EdgeInsets.fromLTRB(16, 0, 16, 8),
            child: NestedPanel(
              tone: SemanticTone.error,
              padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
              child: Row(
                children: <Widget>[
                  Expanded(
                    child: Text(
                      'Esta conversa não foi salva: $saveError',
                      style: context.textTheme.bodySmall,
                    ),
                  ),
                  TextButton(
                    onPressed: () =>
                        ref.read(aiChatProvider.notifier).retrySave(),
                    child: const Text('Salvar de novo'),
                  ),
                ],
              ),
            ),
          ),
        AiChatComposer(compact: widget.compact, enabled: !blocked),
      ],
    );
  }
}
