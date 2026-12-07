import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/features/servers/models/agent_models.dart';
import 'package:netmonitor_app/features/servers/providers/agents_provider.dart';
import 'package:netmonitor_app/features/servers/utils/server_utils.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Agente recusado pela central por versão de protocolo (ADR 031).
void main() {
  const refusalJson = <String, dynamic>{
    'agentProtocol': 7,
    'centralProtocol': 11,
    'agentOlder': true,
    'at': '2026-12-07T17:33:52Z',
  };

  AgentView agent({AgentRefusalView? refusal, bool connected = false}) =>
      AgentView(
        id: 2,
        name: 'srv-hostinger',
        hostKey: 'agent-2',
        status: connected ? 'online' : 'offline',
        connected: connected,
        refusal: refusal,
      );

  test('lê a recusa da API e ignora formato incompleto', () {
    final parsed = AgentView.fromJson(<String, dynamic>{
      'id': 2,
      'name': 'srv-hostinger',
      'status': 'offline',
      'refusal': refusalJson,
    });
    expect(parsed.refusal?.agentProtocol, 7);
    expect(parsed.refusal?.centralProtocol, 11);
    expect(parsed.refusal?.agentOlder, isTrue);
    expect(
      AgentRefusalView.tryFromDynamic(<String, dynamic>{'agentProtocol': 7}),
      isNull,
    );
  });

  test('offline por versão vira "Agente desatualizado" com explicação', () {
    final refused = agent(
      refusal: AgentRefusalView.tryFromDynamic(refusalJson),
    );
    final visual = agentStatusVisual(refused);
    expect(visual.label, 'Agente desatualizado');
    expect(visual.tone, SemanticTone.warning);
    final message = agentRefusalMessage(refused)!;
    expect(message, contains('protocolo 7'));
    expect(message, contains('se reinicia sozinho'));

    const centralOlder = AgentRefusalView(
      agentProtocol: 12,
      centralProtocol: 11,
      agentOlder: false,
    );
    expect(
      agentStatusVisual(agent(refusal: centralOlder)).label,
      'Central desatualizada',
    );
    expect(
      agentRefusalMessage(agent(refusal: centralOlder)),
      contains('Atualize a central'),
    );

    // Sem recusa (ou já conectado) nada muda.
    expect(agentStatusVisual(agent()).label, 'Desconectado');
    expect(agentRefusalMessage(agent()), isNull);
    expect(
      agentRefusalMessage(agent(refusal: centralOlder, connected: true)),
      isNull,
    );
  });

  test('probe:status traz e limpa a recusa sem consultar a API', () {
    final container = ProviderContainer();
    addTearDown(container.dispose);
    final notifier = container.read(agentsProvider.notifier);
    notifier.state = AgentsState(agents: <AgentView>[agent()], loaded: true);

    notifier.applyRealtimeStatus(<String, dynamic>{
      'id': 2,
      'status': 'offline',
      'refusal': refusalJson,
    });
    expect(container.read(agentsProvider).byId(2)?.refusal?.agentProtocol, 7);

    notifier.applyRealtimeStatus(<String, dynamic>{
      'id': 2,
      'status': 'online',
      'refusal': null,
    });
    final reconnected = container.read(agentsProvider).byId(2);
    expect(reconnected?.connected, isTrue);
    expect(reconnected?.refusal, isNull);
  });
}
