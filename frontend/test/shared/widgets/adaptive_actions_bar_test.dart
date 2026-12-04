import 'package:material_ui/material_ui.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

void main() {
  group('AdaptiveActionsBar, AdaptiveActionButton & OverflowActionsMenuButton', () {
    testWidgets(
      'OverflowActionsMenuButton renders high-contrast primaryContainer counter, group dividers, tone colors, and triggers enabled callbacks in Dark & Light themes',
      (tester) async {
        for (final theme in <ThemeData>[AppTheme.dark(), AppTheme.light()]) {
          final fired = <String>[];
          final scheme = theme.colorScheme;
          final semantics = theme.extension<AppSemanticColors>()!;

          final items = <ActionBarItem>[
            ActionBarItem(
              id: 'diag_1',
              label: 'Playbook',
              subtitle: 'Diagnóstico guiado',
              icon: Icons.playlist_play,
              group: 'diagnostic',
              onPressed: () => fired.add('diag_1'),
            ),
            ActionBarItem(
              id: 'diag_2',
              label: 'Port Scan',
              icon: Icons.radar,
              group: 'diagnostic',
              onPressed: () => fired.add('diag_2'),
            ),
            ActionBarItem(
              id: 'snmp_poll',
              label: 'Poll SNMP',
              icon: Icons.sync,
              group: 'snmp',
              loading: true,
              onPressed: () => fired.add('snmp_poll'),
            ),
            ActionBarItem(
              id: 'plugin_act',
              label: 'Ação de plugin',
              icon: Icons.extension_outlined,
              group: 'ext',
              tone: SemanticTone.plugin,
              onPressed: () => fired.add('plugin_act'),
            ),
            ActionBarItem(
              id: 'ask_ai',
              label: 'Perguntar à IA',
              icon: Icons.auto_awesome,
              group: 'ai',
              tone: SemanticTone.ai,
              onPressed: () => fired.add('ask_ai'),
            ),
            ActionBarItem(
              id: 'delete',
              label: 'Excluir',
              icon: Icons.delete_outline,
              destructive: true,
              onPressed: () => fired.add('delete'),
            ),
          ];

          await tester.pumpWidget(
            MaterialApp(
              theme: theme,
              home: Scaffold(
                body: Center(
                  child: SizedBox(
                    width: 280,
                    child: OverflowActionsMenuButton(
                      menuKey: const ValueKey<String>('shared-overflow-menu'),
                      actions: items,
                    ),
                  ),
                ),
              ),
            ),
          );
          await tester.pumpAndSettle();

          expect(tester.takeException(), isNull);
          expect(find.text('Mais ações'), findsOneWidget);
          expect(find.text('6'), findsOneWidget);

          // Verifica alto contraste do botão e do badge contador (primaryContainer / onPrimaryContainer)
          final material = tester.widget<Material>(
            find
                .ancestor(
                  of: find.byKey(
                    const ValueKey<String>('shared-overflow-menu'),
                  ),
                  matching: find.byType(Material),
                )
                .first,
          );
          final shape = material.shape! as RoundedRectangleBorder;
          expect(shape.side.color, scheme.primary);

          final countText = tester.widget<Text>(find.text('6'));
          expect(countText.style?.color, scheme.onPrimaryContainer);
          final countContainer = tester.widget<Container>(
            find
                .ancestor(of: find.text('6'), matching: find.byType(Container))
                .first,
          );
          final countDecoration = countContainer.decoration! as BoxDecoration;
          expect(countDecoration.color, scheme.primaryContainer);

          // Abre o menu e valida agrupamento com divisores + cores semânticas
          // (usa pump com duração fixa porque o item loading exibe CircularProgressIndicator)
          await tester.tap(
            find.byKey(const ValueKey<String>('shared-overflow-menu')),
          );
          await tester.pump();
          await tester.pump(const Duration(milliseconds: 350));

          // 5 grupos/seções distintos: diagnostic (2), snmp (1), ext (1), ai (1), destructive (1) => 4 divisores
          expect(find.byType(PopupMenuDivider), findsNWidgets(4));

          // Loading desabilita o item e exibe sufixo informativo
          expect(find.text('Poll SNMP (em andamento...)'), findsOneWidget);
          final loadingItem = tester.widget<PopupMenuItem<String>>(
            find.ancestor(
              of: find.text('Poll SNMP (em andamento...)'),
              matching: find.byType(PopupMenuItem<String>),
            ),
          );
          expect(loadingItem.enabled, isFalse);

          // Cores semânticas fixas no menu (plugin, IA, error destrutivo)
          final pluginText = tester.widget<Text>(find.text('Ação de plugin'));
          expect(pluginText.style?.color, semantics.plugin);

          final aiText = tester.widget<Text>(find.text('Perguntar à IA'));
          expect(aiText.style?.color, semantics.ai);

          final deleteText = tester.widget<Text>(find.text('Excluir'));
          expect(deleteText.style?.color, scheme.error);

          // Aciona callback de item habilitado
          await tester.tap(find.text('Ação de plugin'));
          await tester.pumpAndSettle();
          expect(fired, equals(<String>['plugin_act']));
        }
      },
    );

    testWidgets(
      'AdaptiveActionsBar.responsive promotes pinInCompact items directly without duplicating them in Mais ações',
      (tester) async {
        final fired = <String>[];

        await tester.pumpWidget(
          MaterialApp(
            theme: AppTheme.light(),
            home: Scaffold(
              body: SizedBox(
                width: 312,
                child: AdaptiveActionsBar.responsive(
                  isCompact: true,
                  compactKey: const ValueKey<String>('responsive-compact'),
                  overflowMenuKey: const ValueKey<String>('responsive-more'),
                  actions: <ActionBarItem>[
                    ActionBarItem(
                      id: 'ping',
                      label: 'Ping rápido',
                      icon: Icons.network_ping,
                      group: 'diag',
                      onPressed: () => fired.add('ping'),
                    ),
                    ActionBarItem(
                      id: 'trace',
                      label: 'Traceroute',
                      icon: Icons.alt_route,
                      group: 'diag',
                      onPressed: () => fired.add('trace'),
                    ),
                    ActionBarItem(
                      id: 'playbook',
                      label: 'Playbook',
                      icon: Icons.playlist_play,
                      group: 'diag',
                      onPressed: () => fired.add('playbook'),
                    ),
                    ActionBarItem(
                      id: 'edit',
                      label: 'Editar',
                      icon: Icons.edit_outlined,
                      group: 'mgmt',
                      emphasis: ActionButtonEmphasis.outlined,
                      pinInCompact: true,
                      onPressed: () => fired.add('edit'),
                    ),
                  ],
                  trailingAction: ActionBarItem(
                    id: 'delete',
                    label: 'Excluir',
                    icon: Icons.delete_outline,
                    destructive: true,
                    onPressed: () => fired.add('delete'),
                  ),
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(tester.takeException(), isNull);
        expect(find.text('Ping rápido'), findsOneWidget);
        expect(find.text('Traceroute'), findsOneWidget);
        expect(find.text('Editar'), findsOneWidget);
        // Contador de overflow = 2 (Playbook + Excluir; Editar NÃO entra no menu)
        expect(find.text('2'), findsOneWidget);

        // 1 toque direto em Editar
        await tester.tap(find.text('Editar'));
        await tester.pumpAndSettle();
        expect(fired, equals(<String>['edit']));

        // Ao abrir Mais ações, Editar continua existindo apenas 1 vez (o botão direto, nunca duplicado no menu)
        await tester.tap(find.byKey(const ValueKey<String>('responsive-more')));
        await tester.pumpAndSettle();
        expect(find.text('Playbook'), findsOneWidget);
        expect(find.text('Excluir'), findsOneWidget);
        expect(find.text('Editar'), findsOneWidget);
        expect(find.byType(PopupMenuDivider), findsOneWidget);
      },
    );

    testWidgets(
      'AdaptiveActionsBar.symmetrical inlines secondary actions up to maxInlineSecondary and collapses above it',
      (tester) async {
        final primary = <ActionBarItem>[
          ActionBarItem(
            id: 'details',
            label: 'Detalhes',
            icon: Icons.open_in_new,
            onPressed: () {},
          ),
          ActionBarItem(
            id: 'ping',
            label: 'Ping rápido',
            icon: Icons.network_ping,
            onPressed: () {},
          ),
        ];

        final twoSecondary = <ActionBarItem>[
          ActionBarItem(
            id: 'up',
            label: 'Até a raiz',
            icon: Icons.north_east,
            onPressed: () {},
          ),
          ActionBarItem(
            id: 'test',
            label: 'Testar enlace',
            icon: Icons.speed,
            onPressed: () {},
          ),
        ];

        await tester.pumpWidget(
          MaterialApp(
            theme: AppTheme.dark(),
            home: Scaffold(
              body: SizedBox(
                width: 340,
                child: AdaptiveActionsBar.symmetrical(
                  primaryActions: primary,
                  secondaryActions: twoSecondary,
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(find.text('Até a raiz'), findsOneWidget);
        expect(find.text('Testar enlace'), findsOneWidget);
        expect(find.byType(OverflowActionsMenuButton), findsNothing);

        final threeSecondary = <ActionBarItem>[
          ...twoSecondary,
          ActionBarItem(
            id: 'edit',
            label: 'Editar',
            icon: Icons.edit_outlined,
            onPressed: () {},
          ),
        ];

        await tester.pumpWidget(
          MaterialApp(
            theme: AppTheme.dark(),
            home: Scaffold(
              body: SizedBox(
                width: 340,
                child: AdaptiveActionsBar.symmetrical(
                  primaryActions: primary,
                  secondaryActions: threeSecondary,
                ),
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(find.byType(OverflowActionsMenuButton), findsOneWidget);
        expect(find.text('3'), findsOneWidget);
      },
    );

    testWidgets(
      'AdaptiveActionButton applies emphasis hierarchy, semantic tones (plugin/error), and loading spinner cleanly',
      (tester) async {
        final theme = AppTheme.light();
        final scheme = theme.colorScheme;
        final semantics = theme.extension<AppSemanticColors>()!;
        var pluginTaps = 0;
        var deleteTaps = 0;

        await tester.pumpWidget(
          MaterialApp(
            theme: theme,
            home: Scaffold(
              body: Wrap(
                spacing: 8,
                children: <Widget>[
                  AdaptiveActionButton(
                    emphasis: ActionButtonEmphasis.primary,
                    item: ActionBarItem(
                      id: 'plugin',
                      label: 'Abrir plugin',
                      icon: Icons.extension_outlined,
                      tone: SemanticTone.plugin,
                      onPressed: () => pluginTaps += 1,
                    ),
                  ),
                  AdaptiveActionButton(
                    emphasis: ActionButtonEmphasis.outlined,
                    item: ActionBarItem(
                      id: 'delete',
                      label: 'Excluir',
                      icon: Icons.delete_outline,
                      destructive: true,
                      onPressed: () => deleteTaps += 1,
                    ),
                  ),
                  AdaptiveActionButton(
                    emphasis: ActionButtonEmphasis.outlined,
                    dense: true,
                    item: ActionBarItem(
                      id: 'busy',
                      label: 'Sincronizando',
                      icon: Icons.sync,
                      loading: true,
                      onPressed: () {},
                    ),
                  ),
                ],
              ),
            ),
          ),
        );
        await tester.pump();

        final pluginBtn = tester.widget<FilledButton>(
          find.ancestor(
            of: find.text('Abrir plugin'),
            matching: find.byType(FilledButton),
          ),
        );
        expect(
          pluginBtn.style?.backgroundColor?.resolve(const <WidgetState>{}),
          semantics.plugin,
        );

        final deleteBtn = tester.widget<OutlinedButton>(
          find.ancestor(
            of: find.text('Excluir'),
            matching: find.byType(OutlinedButton),
          ),
        );
        expect(
          deleteBtn.style?.foregroundColor?.resolve(const <WidgetState>{}),
          scheme.error,
        );
        expect(
          deleteBtn.style?.side?.resolve(const <WidgetState>{})?.color,
          scheme.error,
        );

        final busyBtn = tester.widget<OutlinedButton>(
          find.ancestor(
            of: find.text('Sincronizando'),
            matching: find.byType(OutlinedButton),
          ),
        );
        expect(busyBtn.onPressed, isNull);
        expect(find.byType(CircularProgressIndicator), findsOneWidget);

        await tester.tap(find.text('Abrir plugin'));
        await tester.tap(find.text('Excluir'));
        await tester.pump();
        expect(pluginTaps, 1);
        expect(deleteTaps, 1);
      },
    );
  });
}
