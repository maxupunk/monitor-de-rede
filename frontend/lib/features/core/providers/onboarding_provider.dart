import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/auth/auth_state.dart';
import 'package:netmonitor_app/core/network/api_client.dart';
import 'package:netmonitor_app/core/notifications/notifications_service.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/core/utils/json_parsers.dart';
import 'package:netmonitor_app/features/core/models/settings_models.dart';
import 'package:netmonitor_app/features/core/providers/monitors_provider.dart';
import 'package:netmonitor_app/features/core/providers/settings_provider.dart';
import 'package:netmonitor_app/features/core/providers/snmp_credentials_provider.dart';

@immutable
class OnboardingState {
  const OnboardingState({
    this.status,
    this.loading = false,
    this.saving = false,
    this.showWizard = false,
    this.dismissedInSession = false,
    this.checked = false,
  });

  final OnboardingStatus? status;
  final bool loading;
  final bool saving;
  final bool showWizard;
  final bool dismissedInSession;
  final bool checked;

  OnboardingState copyWith({
    OnboardingStatus? status,
    bool? loading,
    bool? saving,
    bool? showWizard,
    bool? dismissedInSession,
    bool? checked,
  }) {
    return OnboardingState(
      status: status ?? this.status,
      loading: loading ?? this.loading,
      saving: saving ?? this.saving,
      showWizard: showWizard ?? this.showWizard,
      dismissedInSession: dismissedInSession ?? this.dismissedInSession,
      checked: checked ?? this.checked,
    );
  }
}

class OnboardingNotifier extends Notifier<OnboardingState> {
  @override
  OnboardingState build() => const OnboardingState();

  Future<OnboardingStatus?> fetchStatus() async {
    state = state.copyWith(loading: true);
    try {
      final raw = await ref
          .read(apiClientProvider)
          .get<Map<String, dynamic>>('/settings/onboarding');
      final parsed = OnboardingStatus.fromJson(raw);
      state = state.copyWith(status: parsed, loading: false);
      return parsed;
    } catch (_) {
      state = state.copyWith(loading: false);
      return null;
    }
  }

  Future<Map<String, dynamic>?> fetchVpnPreflight() async {
    try {
      return await ref
          .read(apiClientProvider)
          .get<Map<String, dynamic>>('/vpn/preflight');
    } catch (_) {
      return null;
    }
  }

  /// Grava as escolhas do assistente.
  ///
  /// As configurações (preferências, SNMP, VPN, endereço) vêm primeiro e a
  /// falha de uma interrompe com o motivo: gravá-las de novo não duplica nada,
  /// então dá para corrigir e tentar outra vez. Os cadastros (site, rede, DNS,
  /// serviços, agente) vêm depois; o que não entrar volta em `failures`, para a
  /// última etapa dizer o que ficou faltando em vez de "tudo pronto".
  ///
  /// `preferences` nula mantém as gravadas; campo de texto em branco também
  /// não muda nem cria nada.
  Future<({String? agentCommand, List<String> failures})> commitInitialSetup({
    required SystemPreferences? preferences,
    String? defaultSnmpCommunity,
    String? lanAddressOverride,
    String? vpnPublicEndpoint,
    required bool enableNetwork,
    String? siteName,
    String? networkName,
    String? networkCidr,
    String? dnsName,
    String? dnsIp,
    List<String> selectedSaas = const <String>[],
    required bool enableServers,
    String? agentName,
    required bool enableLocalNotifications,
  }) async {
    final api = ref.read(apiClientProvider);
    final settingsNotifier = ref.read(coreSettingsProvider.notifier);

    if (preferences != null &&
        !await settingsNotifier.savePreferences(preferences)) {
      throw Exception(ref.read(coreSettingsProvider).preferencesError);
    }

    // A comunidade SNMP padrão vira a credencial padrão (`snmp_profiles`).
    final community = (defaultSnmpCommunity ?? '').trim();
    if (enableNetwork && community.isNotEmpty) {
      await ref
          .read(snmpCredentialsProvider.notifier)
          .saveDefaultCommunity(community);
    }

    // O endpoint da etapa VPN vira o `publicEndpoint` do servidor WireGuard;
    // o `PUT` cria o servidor com os padrões quando ele ainda não existe.
    final endpoint = (vpnPublicEndpoint ?? '').trim();
    if (endpoint.isNotEmpty) {
      await api.put<dynamic>(
        '/vpn/server',
        data: <String, dynamic>{'publicEndpoint': endpoint},
      );
    }

    var lan = (lanAddressOverride ?? '').trim();
    if (lan.isNotEmpty) {
      await settingsNotifier.fetchServerAddresses(force: true);
      final existing = ref.read(coreSettingsProvider);
      // Sem a lista de verdade, gravar apagaria as correções e os endereços
      // personalizados que já existem.
      if (existing.addressesError != null) {
        throw Exception(existing.addressesError);
      }
      final current = existing.addresses
          .where((entry) => entry.id == 'lan')
          .firstOrNull;
      // Igual ao que já vale: gravar congelaria o detectado, e a lista
      // continuaria mostrando este IP depois de o servidor mudar de endereço.
      if (current?.value == lan) {
        lan = '';
      }
    }
    if (lan.isNotEmpty) {
      final existing = ref.read(coreSettingsProvider);
      final existingOverrides = <String, String>{
        for (final entry in existing.addresses)
          if (entry.overridden &&
              entry.value != null &&
              entry.value!.isNotEmpty &&
              entry.kind != 'custom')
            entry.id: entry.value!,
      };
      final existingCustom = <Map<String, dynamic>>[
        for (final entry in existing.addresses)
          if (entry.kind == 'custom' &&
              entry.value != null &&
              entry.value!.isNotEmpty)
            <String, dynamic>{
              'id': entry.id,
              'label': entry.label,
              'value': entry.value,
            },
      ];
      existingOverrides['lan'] = lan;
      final saved = await settingsNotifier.saveServerAddresses(
        overrides: existingOverrides,
        custom: existingCustom,
        preferredId: existing.preferredAddressId ?? 'lan',
        domainHttps: existing.domainHttps,
      );
      if (!saved) {
        throw Exception(ref.read(coreSettingsProvider).addressesError);
      }
    }

    final failures = <String>[];
    Future<void> attempt(String what, Future<void> Function() action) async {
      try {
        await action();
      } catch (err) {
        failures.add('$what: ${describeError(err)}');
      }
    }

    if (enableNetwork) {
      int? createdSiteId;
      final cleanSite = (siteName ?? '').trim();
      if (cleanSite.isNotEmpty) {
        await attempt('Site "$cleanSite"', () async {
          // Outra aba, ou uma rodada anterior, pode já ter criado o mesmo.
          final existing = asJsonMapList(await api.get<dynamic>('/sites'))
              .where(
                (site) =>
                    site['name']?.toString().trim().toLowerCase() ==
                    cleanSite.toLowerCase(),
              )
              .firstOrNull;
          final site =
              existing ??
              await api.post<Map<String, dynamic>>(
                '/sites',
                data: <String, dynamic>{'name': cleanSite},
              );
          createdSiteId = parseIntOrNull(site['id']);
        });
      }
      final cleanNet = (networkName ?? '').trim();
      final cleanCidr = (networkCidr ?? '').trim();
      if (cleanCidr.isNotEmpty) {
        await attempt('Rede $cleanCidr', () async {
          final exists = asJsonMapList(
            await api.get<dynamic>('/networks'),
          ).any((network) => network['cidr'] == cleanCidr);
          if (exists) return;
          await api.post<dynamic>(
            '/networks',
            data: <String, dynamic>{
              'name': cleanNet.isEmpty ? cleanCidr : cleanNet,
              'cidr': cleanCidr,
              'siteId': ?createdSiteId,
            },
          );
        });
      }
      final cleanDnsIp = (dnsIp ?? '').trim();
      final cleanDnsName = (dnsName ?? '').trim();
      if (cleanDnsIp.isNotEmpty) {
        await attempt('DNS $cleanDnsIp', () async {
          final exists = asJsonMapList(
            await api.get<dynamic>('/dns/servers'),
          ).any((server) => server['address'] == cleanDnsIp);
          if (exists) return;
          await api.post<dynamic>(
            '/dns/servers',
            data: <String, dynamic>{
              'name': cleanDnsName.isEmpty ? cleanDnsIp : cleanDnsName,
              'address': cleanDnsIp,
            },
          );
        });
      }
      if (selectedSaas.isNotEmpty) {
        await attempt(
          'Serviços externos',
          () => ref
              .read(monitorsProvider.notifier)
              .provisionSaasPresets(selectedSaas),
        );
      }
    }

    String? agentCommand;
    final cleanAgent = (agentName ?? '').trim();
    if (enableServers && cleanAgent.isNotEmpty) {
      await attempt('Agente "$cleanAgent"', () async {
        final agentRes = await api.post<Map<String, dynamic>>(
          '/agents',
          data: <String, dynamic>{'name': cleanAgent},
        );
        final enrollment = asJsonMap(agentRes['enrollment']);
        final commands = asJsonMap(enrollment['commands']);
        agentCommand =
            (commands['docker'] ?? enrollment['code'] ?? agentRes['token'])
                as String?;
      });
    }

    await ref
        .read(notificationsProvider.notifier)
        .setLocalNotificationsEnabled(enableLocalNotifications);
    if (!await completeOnboarding()) {
      failures.add(
        'A conclusão não foi registrada no servidor: o assistente pode abrir '
        'de novo no próximo acesso.',
      );
    }
    return (agentCommand: agentCommand, failures: failures);
  }

  Future<bool> checkAndOpenIfNeeded() async {
    if (state.checked || state.dismissedInSession) return false;
    final auth = ref.read(authProvider);
    if (!auth.isAuthenticated || !auth.isAdmin) return false;

    state = state.copyWith(checked: true);
    final st = await fetchStatus();
    if (st != null && st.needsOnboarding && !st.completed) {
      state = state.copyWith(showWizard: true);
      return true;
    }
    return false;
  }

  /// Abre com o estado do servidor já lido: é ele que diz ao assistente o que
  /// já existe e não pode ser refeito com os valores de exemplo.
  Future<void> openWizard() async {
    await fetchStatus();
    state = state.copyWith(showWizard: true);
  }

  void dismissWizard({bool persistOnServer = false}) {
    state = state.copyWith(showWizard: false, dismissedInSession: true);
    if (persistOnServer) {
      completeOnboarding();
    }
  }

  void markIntentChosen() {
    if (state.status != null) {
      state = state.copyWith(
        status: state.status!.copyWith(intentChosen: true),
      );
    }
  }

  Future<bool> completeOnboarding() async {
    state = state.copyWith(saving: true);
    try {
      final saved = asJsonMap(
        await ref
            .read(apiClientProvider)
            .post<dynamic>('/settings/onboarding/complete'),
      );
      state = state.copyWith(
        saving: false,
        status: state.status?.copyWith(
          completed: true,
          completedAt: saved['completedAt']?.toString(),
          needsOnboarding: false,
        ),
      );
      return true;
    } catch (_) {
      state = state.copyWith(saving: false);
      return false;
    }
  }
}

final onboardingProvider =
    NotifierProvider<OnboardingNotifier, OnboardingState>(
      OnboardingNotifier.new,
    );
