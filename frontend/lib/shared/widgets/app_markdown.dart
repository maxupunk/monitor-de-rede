import 'package:flutter_markdown_plus/flutter_markdown_plus.dart';
import 'package:material_ui/material_ui.dart';

/// Markdown com a tipografia e as cores do tema do app.
///
/// O `flutter_markdown_plus` ainda é construído sobre o
/// `package:flutter/material.dart`, cujo `Theme` não é o do `material_ui` que o
/// app usa: sem uma folha de estilo completa ele cairia no tema claro padrão
/// (texto escuro sobre o fundo do tema escuro). Por isso a folha sai sempre de
/// [styleSheetOf], e a seleção de texto usa a [SelectionArea] do `material_ui`
/// em vez do `selectable` do pacote — o menu de contexto dele procura as
/// localizações do Material antigo, que o app não registra.
class AppMarkdown extends StatelessWidget {
  const AppMarkdown({
    super.key,
    required this.data,
    this.selectable = false,
    this.onTapLink,
    this.styleSheet,
  });

  final String data;
  final bool selectable;
  final MarkdownTapLinkCallback? onTapLink;

  /// Folha completa a usar no lugar da padrão; parta de [styleSheetOf] e
  /// ajuste com `copyWith`.
  final MarkdownStyleSheet? styleSheet;

  /// A folha padrão do app, equivalente ao `MarkdownStyleSheet.fromTheme`
  /// sobre o tema atual.
  static MarkdownStyleSheet styleSheetOf(BuildContext context) {
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;
    final text = theme.textTheme;
    final body = text.bodyMedium ?? const TextStyle(fontSize: 14);
    return MarkdownStyleSheet(
      a: TextStyle(color: scheme.primary),
      p: body,
      pPadding: EdgeInsets.zero,
      code: body.copyWith(
        backgroundColor: scheme.surfaceContainerHigh,
        fontFamily: 'monospace',
        fontSize: (body.fontSize ?? 14) * 0.85,
      ),
      h1: text.headlineSmall,
      h1Padding: EdgeInsets.zero,
      h2: text.titleLarge,
      h2Padding: EdgeInsets.zero,
      h3: text.titleMedium,
      h3Padding: EdgeInsets.zero,
      h4: text.bodyLarge,
      h4Padding: EdgeInsets.zero,
      h5: text.bodyLarge,
      h5Padding: EdgeInsets.zero,
      h6: text.bodyLarge,
      h6Padding: EdgeInsets.zero,
      em: const TextStyle(fontStyle: FontStyle.italic),
      strong: const TextStyle(fontWeight: FontWeight.bold),
      del: const TextStyle(decoration: TextDecoration.lineThrough),
      blockquote: body,
      img: body,
      checkbox: body.copyWith(color: scheme.primary),
      blockSpacing: 8,
      listIndent: 24,
      listBullet: body,
      listBulletPadding: const EdgeInsets.only(right: 4),
      tableHead: const TextStyle(fontWeight: FontWeight.w600),
      tableBody: body,
      tableHeadAlign: TextAlign.center,
      tablePadding: const EdgeInsets.only(bottom: 4),
      tableBorder: TableBorder.all(color: scheme.outlineVariant),
      tableColumnWidth: const FlexColumnWidth(),
      tableCellsPadding: const EdgeInsets.fromLTRB(16, 8, 16, 8),
      tableCellsDecoration: const BoxDecoration(),
      blockquotePadding: const EdgeInsets.symmetric(
        horizontal: 12,
        vertical: 4,
      ),
      blockquoteDecoration: BoxDecoration(
        color: scheme.surfaceContainerHighest,
        borderRadius: BorderRadius.circular(3),
        border: Border(left: BorderSide(color: scheme.primary, width: 3)),
      ),
      codeblockPadding: const EdgeInsets.all(8),
      codeblockDecoration: BoxDecoration(
        color: scheme.surfaceContainerLowest,
        borderRadius: BorderRadius.circular(2),
      ),
      horizontalRuleDecoration: BoxDecoration(
        border: Border(top: BorderSide(width: 5, color: theme.dividerColor)),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final body = MarkdownBody(
      data: data,
      onTapLink: onTapLink,
      styleSheet: styleSheet ?? styleSheetOf(context),
    );
    return selectable ? SelectionArea(child: body) : body;
  }
}
