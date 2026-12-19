import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:netmonitor_app/areas/area_registry.dart';
import 'package:netmonitor_app/core/navigation/build_nav_sections.dart';
import 'package:netmonitor_app/core/navigation/nav_models.dart';
import 'package:netmonitor_app/features/servers/utils/registry_presentation.dart';
import 'package:netmonitor_app/shared/widgets/shell_navigation_bars.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

void main() {
  late final List<NavSection> sections;

  setUpAll(() {
    sections = buildNavSections(const NavContext(isAdmin: true), allNavEntries);
  });

  group('resolveActiveNavTarget', () {
    test('/deploys/runners ativa só "Runners do GitHub", não "Deploys"', () {
      expect(
        resolveActiveNavTarget(sections, Uri.parse('/deploys/runners')),
        '/deploys/runners',
      );
    });

    test('/deploys ativa só "Deploys"', () {
      expect(
        resolveActiveNavTarget(sections, Uri.parse('/deploys')),
        '/deploys',
      );
    });

    test(
      '/registry?tab=\$kRegistryVulnerabilitiesTab ativa só "Vulnerabilidades (CVE)", não "Registry"',
      () {
        expect(
          resolveActiveNavTarget(
            sections,
            Uri.parse('/registry?tab=$kRegistryVulnerabilitiesTab'),
          ),
          '/registry?tab=$kRegistryVulnerabilitiesTab',
        );
      },
    );

    test('/registry ativa só "Registry"', () {
      expect(
        resolveActiveNavTarget(sections, Uri.parse('/registry')),
        '/registry',
      );
    });

    test('/docker/containers ativa "Docker"', () {
      expect(
        resolveActiveNavTarget(sections, Uri.parse('/docker/containers')),
        '/docker',
      );
    });

    test('groupOfPath aceita Uri e String preservando especificidade', () {
      final appSections = buildNavSections(
        const NavContext(
          isAdmin: false,
          apps: <NavApp>[NavApp(id: 7, title: 'Wi-Fi Frota', icon: Icons.wifi)],
        ),
        allNavEntries,
      );
      expect(groupOfPath(appSections, Uri.parse('/apps/7')), 'Aplicativos');
      expect(groupOfPath(appSections, '/apps/7'), 'Aplicativos');
      expect(groupOfPath(appSections, Uri.parse('/devices')), isNull);
    });
  });

  group('ShellNavigationDrawer destaque único', () {
    Future<void> pumpDrawer(WidgetTester tester, Uri uri) async {
      tester.view.physicalSize = const Size(800, 2400);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(() {
        tester.view.resetPhysicalSize();
        tester.view.resetDevicePixelRatio();
      });

      await tester.pumpWidget(
        MaterialApp(
          theme: AppTheme.dark(),
          home: Scaffold(
            body: ShellNavigationDrawer(
              sections: sections,
              currentUri: uri,
              expandedGroups: const <String>{},
              onToggleGroup: (_) {},
              onNavigate: (_) {},
              onAction: (_) {},
              onCustomizeMenu: () {},
            ),
          ),
        ),
      );
    }

    bool isTileSelected(WidgetTester tester, String title) {
      final scheme = Theme.of(tester.element(find.text(title))).colorScheme;
      final text = tester.widget<Text>(find.text(title));
      return text.style?.color == scheme.onPrimaryContainer &&
          text.style?.fontWeight == FontWeight.w700;
    }

    testWidgets('/deploys/runners destaca apenas "Runners do GitHub"', (
      tester,
    ) async {
      await pumpDrawer(tester, Uri.parse('/deploys/runners'));
      expect(isTileSelected(tester, 'Runners do GitHub'), isTrue);
      expect(isTileSelected(tester, 'Deploys'), isFalse);
    });

    testWidgets('/deploys destaca apenas "Deploys"', (tester) async {
      await pumpDrawer(tester, Uri.parse('/deploys'));
      expect(isTileSelected(tester, 'Deploys'), isTrue);
      expect(isTileSelected(tester, 'Runners do GitHub'), isFalse);
    });

    testWidgets(
      '/registry?tab=\$kRegistryVulnerabilitiesTab destaca apenas "Vulnerabilidades (CVE)"',
      (tester) async {
        await pumpDrawer(
          tester,
          Uri.parse('/registry?tab=$kRegistryVulnerabilitiesTab'),
        );
        expect(isTileSelected(tester, 'Vulnerabilidades (CVE)'), isTrue);
        expect(isTileSelected(tester, 'Registry'), isFalse);
      },
    );

    testWidgets('/registry destaca apenas "Registry"', (tester) async {
      await pumpDrawer(tester, Uri.parse('/registry'));
      expect(isTileSelected(tester, 'Registry'), isTrue);
      expect(isTileSelected(tester, 'Vulnerabilidades (CVE)'), isFalse);
    });

    testWidgets('/docker/containers destaca "Docker"', (tester) async {
      await pumpDrawer(tester, Uri.parse('/docker/containers'));
      expect(isTileSelected(tester, 'Docker'), isTrue);
    });
  });
}
