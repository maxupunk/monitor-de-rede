import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/core/utils/formatters.dart';
import 'package:netmonitor_app/features/firewall/models/firewall_models.dart';
import 'package:netmonitor_app/features/firewall/providers/firewall_providers.dart';
import 'package:netmonitor_app/features/firewall/utils/firewall_presentation.dart';

void main() {
  group('formatPps (DRY formatters.dart)', () {
    test('formata taxas de pacotes por segundo corretamente', () {
      expect(formatPps(0), '0 pps');
      expect(formatPps(42), '42 pps');
      expect(formatPps(1250), '1.3 kpps');
      expect(formatPps(3400000), '3.4 Mpps');
      expect(formatPps(null), '0 pps');
    });
  });

  group('Firewall models & parsing defensivo', () {
    test('parseia FirewallTargetSummary para Debian, OpenWrt e MikroTik', () {
      final debian = FirewallTargetSummary.fromJson(<String, dynamic>{
        'id': 1,
        'name': 'app-prod-01',
        'targetKind': 'linux_agent',
        'driverKind': 'debian_nftables',
        'probeId': 10,
        'status': 'synced',
        'agentPermission': 'write',
        'canApply': true,
        'managementGuardEnabled': true,
        'activeRevisionVersion': 12,
        'activeBlocksCount': 4,
        'openThreatsCount': 1,
        'capabilities': <String, dynamic>{
          'supportsCoexistenceModes': true,
          'supportsLogicalNetworks': false,
          'supportsGeoipCountry': true,
          'artifactFormat': 'nftables',
        },
      });
      expect(debian.targetKind, FirewallTargetKind.linuxAgent);
      expect(debian.driverKind, FirewallDriverKind.debianNftables);
      expect(debian.agentPermission, FirewallAgentPermission.write);
      expect(debian.canApply, isTrue);
      expect(debian.capabilities.supportsCoexistenceModes, isTrue);
      expect(
        debian.capabilities.artifactFormat,
        FirewallArtifactFormat.nftables,
      );

      final mikrotik = FirewallTargetSummary.fromJson(<String, dynamic>{
        'id': 2,
        'name': 'core-mikrotik',
        'targetKind': 'mikrotik_device',
        'driverKind': 'mikrotik_routeros',
        'deviceId': 22,
        'status': 'pending_confirm',
        'agentPermission': 'write',
        'canApply': true,
        'pendingTx': <String, dynamic>{
          'transactionId': 'tx-99',
          'revisionId': 5,
          'confirmDeadline': '2026-12-30T22:01:00Z',
          'remainingSecs': 48,
          'serverNow': '2026-12-30T22:00:12Z',
        },
        'capabilities': <String, dynamic>{
          'supportsDryRunNative': false,
          'supportsAtomicCommit': false,
          'supportsTrafficFlowExport': true,
          'artifactFormat': 'routeros_script',
        },
      });
      expect(mikrotik.driverKind, FirewallDriverKind.mikrotikRouterOs);
      expect(mikrotik.pendingTx?.remainingSecs, 48);
      expect(mikrotik.capabilities.supportsDryRunNative, isFalse);
      expect(
        mikrotik.capabilities.artifactFormat,
        FirewallArtifactFormat.routerosScript,
      );
    });

    test(
      'aplica frame SSE ao FirewallTrafficSnapshot preservando natTarget e asnOrg',
      () {
        final snap = FirewallTrafficSnapshot.fromJson(<String, dynamic>{
          'targetId': 12,
          'targetName': 'gw-mikrotik',
          'driverKind': 'mikrotik_routeros',
          'sampleIntervalMs': 5000,
          'capabilities': <String, dynamic>{
            'geoip': true,
            'trafficFlow': true,
            'fasttrackActive': true,
          },
          'flows': <Map<String, dynamic>>[
            <String, dynamic>{
              'id': 'f1',
              'srcNodeId': 'internet',
              'dstNodeId': 'host:192.168.10.20',
              'srcIp': '203.0.113.50',
              'dstIp': '198.51.100.10',
              'dstPort': 8443,
              'proto': 'tcp',
              'verdict': 'nat',
              'natTarget': '192.168.10.20:443',
              'bps': 1850000,
              'pps': 210,
              'country': 'BR',
              'asn': 26599,
              'asnOrg': 'Telefonica Brasil',
            },
          ],
          'overflow': <String, dynamic>{
            'otherFlowsCount': 142,
            'otherAllowedBps': 610200,
            'otherBlockedPps': 4,
          },
        });
        expect(snap.sampleIntervalMs, 5000);
        expect(snap.flows.single.natTarget, '192.168.10.20:443');
        expect(snap.flows.single.asnOrg, 'Telefonica Brasil');
        expect(snap.overflow.otherFlowsCount, 142);

        final updated = snap.applyFrame(
          FirewallTrafficFrame.fromJson(<String, dynamic>{
            'targetId': 12,
            'seq': 2,
            'sampleIntervalMs': 2000,
            'totals': <String, dynamic>{'allowedBps': 2000000, 'blockedPps': 5},
            'point': <String, dynamic>{
              'ts': '2026-12-30T21:00:02Z',
              'allowedBps': 2000000,
              'blockedPps': 5,
              'activeConns': 40,
            },
          }),
        );
        expect(updated.seq, 2);
        expect(updated.series.length, 1);
        expect(updated.totals.blockedPps, 5);
      },
    );
  });

  group('FirewallTargetsNotifier SSE & seleção', () {
    test(
      'atualiza estado por firewall:snapshot e firewall:apply_progress sem HTTP',
      () {
        final container = ProviderContainer();
        addTearDown(container.dispose);

        final notifier = container.read(firewallTargetsProvider.notifier);
        notifier.applySnapshot(<String, dynamic>{
          'targets': <Map<String, dynamic>>[
            <String, dynamic>{
              'id': 1,
              'name': 'srv-debian',
              'targetKind': 'linux_agent',
              'driverKind': 'debian_nftables',
              'status': 'synced',
              'agentPermission': 'write',
              'canApply': true,
            },
            <String, dynamic>{
              'id': 2,
              'name': 'gw-openwrt',
              'targetKind': 'openwrt_device',
              'driverKind': 'openwrt_fw4',
              'status': 'drift',
              'agentPermission': 'write',
              'canApply': true,
            },
          ],
        });

        var st = container.read(firewallTargetsProvider);
        expect(st.loaded, isTrue);
        expect(st.targets.length, 2);
        // resolveSingleTarget prioriza alvo em drift quando "Todos os alvos" está ativo.
        expect(st.resolveSingleTarget()?.id, 2);

        notifier.applyProgress(<String, dynamic>{
          'targetId': 1,
          'transactionId': 'tx-1',
          'revisionId': 7,
          'stage': 'pending_confirm',
          'confirmDeadline': '2026-12-30T22:01:00Z',
          'remainingSecs': 55,
          'serverNow': '2026-12-30T22:00:05Z',
        });
        st = container.read(firewallTargetsProvider);
        expect(st.targetById(1)?.status, FirewallTargetStatus.pendingConfirm);
        expect(st.targetById(1)?.pendingTx?.remainingSecs, 55);
        // pendingTx tem prioridade sobre drift na resolução de alvo único.
        expect(st.resolveSingleTarget()?.id, 1);

        notifier.applyProgress(<String, dynamic>{
          'targetId': 1,
          'transactionId': 'tx-1',
          'stage': 'confirmed',
        });
        st = container.read(firewallTargetsProvider);
        expect(st.targetById(1)?.status, FirewallTargetStatus.synced);
        expect(st.targetById(1)?.pendingTx, isNull);
      },
    );
  });

  group('Apresentação (frases humanas e diagnósticos)', () {
    test('describeFirewallRule gera frase legível em português', () {
      const rule = FirewallRule(
        id: 'r1',
        name: 'HTTPS',
        direction: 'input',
        srcZone: 'wan',
        destZone: 'dmz',
        service: FirewallServiceMatch(proto: 'tcp', ports: <String>['443']),
        action: 'accept',
      );
      final desc = describeFirewallRule(rule);
      expect(desc, contains('Permitir'));
      expect(desc, contains('443/TCP'));
      expect(desc, contains('WAN'));
      expect(desc, contains('DMZ'));
    });

    test(
      'mapeia códigos diagnósticos críticos de Debian, OpenWrt e MikroTik',
      () {
        expect(
          diagnosticTitle('agent_isolated_netns'),
          contains('container bridge'),
        );
        expect(
          diagnosticTitle('agent_missing_cap_net_admin'),
          contains('CAP_NET_ADMIN'),
        );
        expect(
          diagnosticTitle('management_guard_violation'),
          contains('Anti-Lockout'),
        );
        expect(diagnosticTitle('openwrt_legacy_fw3'), contains('fw3'));
        expect(
          diagnosticTitle('routeros_fasttrack_detected'),
          contains('FastTrack'),
        );
        expect(diagnosticTone('blocker'), diagnosticTone('error'));
        const blockerDiag = DriverDiagnostic(
          code: 'management_guard_violation',
          severity: 'blocker',
          message: 'Conflito com SSH',
        );
        expect(blockerDiag.isBlocker, isTrue);
      },
    );
  });

  group('Contrato JSON Rust (CanonicalRuleset round-trip)', () {
    test(
      'serializa e desserializa CanonicalRuleset no formato serde exato do backend Rust',
      () {
        final ruleId = generateFirewallUuidV4();
        final natId = generateFirewallUuidV4();
        final uuidRegex = RegExp(
          r'^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$',
        );
        expect(uuidRegex.hasMatch(ruleId), isTrue);
        expect(uuidRegex.hasMatch(natId), isTrue);

        final ruleset = CanonicalRuleset(
          defaults: const FirewallDefaultPolicies(
            input: 'drop',
            output: 'accept',
            forward: 'drop',
            synFlood: true,
            dropInvalid: true,
            allowEstablished: true,
            allowLoopback: true,
            ipv6: false,
          ),
          zones: const <FirewallZone>[
            FirewallZone(
              id: 'wan',
              name: 'WAN',
              role: 'wan',
              interfaces: <String>['eth0'],
              logicalNetworks: <String>['wan'],
              masquerade: true,
            ),
          ],
          zoneForwardings: const <FirewallZoneForwarding>[
            FirewallZoneForwarding(
              id: 'fwd-lan-wan',
              srcZone: 'lan',
              destZone: 'wan',
              family: 'any',
            ),
          ],
          addressGroups: const <FirewallAddressGroup>[
            FirewallAddressGroup(
              id: 'office',
              name: 'Escritório',
              entries: <FirewallAddressEntry>[
                FirewallAddressEntry(kind: 'ip', value: '203.0.113.10'),
                FirewallAddressEntry(kind: 'cidr', value: '10.8.0.0/24'),
                FirewallAddressEntry(
                  kind: 'range',
                  value: '10.0.0.10-10.0.0.20',
                ),
                FirewallAddressEntry(kind: 'mac', value: 'aa:bb:cc:dd:ee:ff'),
                FirewallAddressEntry(kind: 'country', value: 'br'),
                FirewallAddressEntry(kind: 'fqdn', value: 'vpn.example.com'),
              ],
            ),
          ],
          serviceGroups: const <FirewallServiceGroup>[
            FirewallServiceGroup(
              id: 'web',
              name: 'Web',
              proto: 'tcp',
              ports: <String>['80', '443', '8000-8010'],
            ),
          ],
          rules: <FirewallRule>[
            FirewallRule(
              id: ruleId,
              name: 'Permitir Web',
              priority: 100,
              direction: 'input',
              family: 'any',
              srcZone: 'wan',
              src: const FirewallAddressMatch(
                groupIds: <String>['office'],
                negate: false,
              ),
              service: const FirewallServiceMatch(
                proto: 'tcp',
                ports: <String>['443', '8000-8010'],
              ),
              action: 'reject',
              rejectWith: 'tcp_reset',
              rateLimit: const FirewallRateLimit(
                rate: 30,
                unit: 'minute',
                burst: 10,
              ),
              schedule: const FirewallRuleSchedule(
                startTime: '08:00',
                endTime: '18:00',
                days: <String>['mon', 'fri'],
                utc: true,
              ),
              origin: 'wizard',
              wizardTemplate: 'allow-port',
            ),
          ],
          natRules: <FirewallNatRule>[
            FirewallNatRule(
              id: natId,
              name: 'HTTPS Proxy',
              kind: 'port_forward',
              srcZone: 'wan',
              destZone: 'lan',
              proto: 'tcp',
              externalPort: '443',
              internalIp: '192.168.1.20',
              internalPort: '8443',
              reflection: true,
            ),
          ],
          managementGuard: const FirewallManagementGuard(
            enabled: true,
            sshPorts: <int>[22, 2222],
            managementCidrs: <String>['10.8.0.0/24'],
            preserveAgentEgress: true,
            preserveEstablished: true,
          ),
        );

        final json = ruleset.toJson();

        final defaults = json['defaults'] as Map<String, dynamic>;
        expect(defaults['synFloodProtection'], isTrue);
        expect(defaults['allowEstablishedRelated'], isTrue);
        expect(defaults['ipv6Enabled'], isFalse);

        final guard = json['managementGuard'] as Map<String, dynamic>;
        expect(guard['preserveSshPorts'], <int>[22, 2222]);
        expect(guard['preserveManagementCidrs'], <String>['10.8.0.0/24']);
        expect(guard['preserveAgentEgress'], isTrue);
        expect(guard['preserveEstablished'], isTrue);

        final addrEntries =
            ((json['addressGroups'] as List).first as Map)['entries'] as List;
        expect(addrEntries[0], <String, dynamic>{
          'kind': 'ip',
          'ip': '203.0.113.10',
        });
        expect(addrEntries[1], <String, dynamic>{
          'kind': 'cidr',
          'cidr': '10.8.0.0/24',
        });
        expect(addrEntries[2], <String, dynamic>{
          'kind': 'range',
          'start': '10.0.0.10',
          'end': '10.0.0.20',
        });
        expect(addrEntries[3], <String, dynamic>{
          'kind': 'mac',
          'mac': 'aa:bb:cc:dd:ee:ff',
        });
        expect(addrEntries[4], <String, dynamic>{
          'kind': 'country',
          'code': 'BR',
        });
        expect(addrEntries[5], <String, dynamic>{
          'kind': 'fqdn',
          'hostname': 'vpn.example.com',
        });

        final ruleJson = (json['rules'] as List).first as Map<String, dynamic>;
        expect(ruleJson['family'], 'any');
        expect(ruleJson['action'], <String, dynamic>{
          'kind': 'reject',
          'with': 'tcp_reset',
        });
        expect(ruleJson['origin'], <String, dynamic>{
          'kind': 'wizard',
          'template': 'allow-port',
        });
        expect(ruleJson['src'], <String, dynamic>{
          'kind': 'group_ref',
          'group_id': 'office',
          'negate': false,
        });
        expect((ruleJson['service'] as Map)['kind'], 'inline');
        expect(ruleJson['rateLimit'], <String, dynamic>{
          'count': 30,
          'per': 'minute',
          'burst': 10,
        });
        expect(ruleJson['schedule'], <String, dynamic>{
          'startTime': '08:00',
          'stopTime': '18:00',
          'weekdays': <String>['mon', 'fri'],
          'utc': true,
        });

        final natJson =
            (json['natRules'] as List).first as Map<String, dynamic>;
        final natKind = natJson['nat'] as Map<String, dynamic>;
        expect(natKind['kind'], 'port_forward');
        expect(natKind['externalPort'], <String, dynamic>{
          'kind': 'single',
          'port': 443,
        });
        expect(natKind['internalPort'], <String, dynamic>{
          'kind': 'single',
          'port': 8443,
        });

        final decoded = CanonicalRuleset.fromJson(json);
        expect(decoded.defaults.ipv6, isFalse);
        expect(decoded.managementGuard.sshPorts, <int>[22, 2222]);
        expect(decoded.rules.single.id, ruleId);
        expect(decoded.rules.single.action, 'reject');
        expect(decoded.rules.single.rejectWith, 'tcp_reset');
        expect(decoded.rules.single.origin, 'wizard');
        expect(decoded.rules.single.src.groupIds, <String>['office']);
        expect(decoded.rules.single.service.ports, <String>[
          '443',
          '8000-8010',
        ]);
        expect(decoded.rules.single.rateLimit?.rate, 30);
        expect(decoded.rules.single.schedule?.endTime, '18:00');
        expect(decoded.natRules.single.externalPort, '443');
        expect(decoded.natRules.single.internalPort, '8443');
        expect(decoded.natRules.single.reflection, isTrue);

        final feed = FirewallReputationFeed.fromJson(<String, dynamic>{
          'id': 1,
          'slug': 'spamhaus_drop',
          'name': 'Spamhaus DROP',
          'url': 'https://example.com/drop.txt',
          'entryCount': 950,
          'isBuiltin': true,
        });
        expect(feed.entriesCount, 950);
        expect(feed.builtin, isTrue);

        final approvedSvc = FirewallKnownService.fromJson(<String, dynamic>{
          'id': 10,
          'targetId': 3,
          'proto': 'tcp',
          'port': 443,
          'status': 'approved',
          'source': 'manual',
          'notes': 'Reverse proxy HTTPS',
          'firstSeenAt': '2026-12-30T20:00:00Z',
        });
        expect(approvedSvc.approved, isTrue);
        expect(approvedSvc.notes, 'Reverse proxy HTTPS');
        expect(approvedSvc.label, 'Reverse proxy HTTPS');
        expect(approvedSvc.createdAt, '2026-12-30T20:00:00Z');

        final ignoredSvc = FirewallKnownService.fromJson(<String, dynamic>{
          'id': 11,
          'targetId': 3,
          'proto': 'udp',
          'port': 51820,
          'status': 'ignored',
          'source': 'manual',
        });
        expect(ignoredSvc.approved, isFalse);
        expect(ignoredSvc.status, 'ignored');

        final sup = FirewallThreatSuppression.fromJson(<String, dynamic>{
          'id': 20,
          'targetId': 3,
          'threatKind': 'port_scan',
          'matchType': 'cidr',
          'matchValue': '10.8.0.0/24',
          'reason': 'Scanner interno autorizado',
          'expiresAt': '2026-12-31T20:00:00Z',
          'createdAt': '2026-12-30T20:00:00Z',
        });
        expect(sup.matchType, 'cidr');
        expect(sup.matchValue, '10.8.0.0/24');
        expect(sup.cidr, '10.8.0.0/24');

        final payload = FirewallThreatsNotifier.buildCreateSuppressionPayload(
          targetId: 3,
          threatKind: 'port_scan',
          matchValue: '203.0.113.50',
          reason: 'Teste de conectividade',
          ttlHours: 24,
          now: DateTime.utc(2026, 12, 30, 12, 0),
        );
        expect(payload['matchType'], 'ip');
        expect(payload['matchValue'], '203.0.113.50');
        expect(payload['expiresAt'], '2026-12-31T12:00:00.000Z');
        expect(payload.containsKey('cidr'), isFalse);
        expect(payload.containsKey('ttlHours'), isFalse);

        // F-08: PaginationMeta usa currentPage/perPage.
        final connPage = FirewallConnectionsPage.fromJson(<String, dynamic>{
          'data': const <Map<String, dynamic>>[],
          'meta': <String, dynamic>{
            'currentPage': 2,
            'perPage': 25,
            'total': 80,
          },
        });
        expect(connPage.page, 2);
        expect(connPage.limit, 25);
        expect(connPage.total, 80);
        expect(connPage.hasMore, isTrue);

        // F-09: ThreatDetectedEventDto envia detectedAt e alertEventId.
        final notice = FirewallThreatNotice.fromJson(<String, dynamic>{
          'targetId': 4,
          'threatKind': 'port_scan',
          'severity': 'high',
          'sourceIp': '198.51.100.77',
          'alertEventId': 99,
          'detectedAt': '2026-12-31T01:02:03Z',
        });
        expect(notice.alertEventId, 99);
        expect(notice.occurredAt, '2026-12-31T01:02:03Z');

        // F-10: Parser DRY de endereços classifica todos os tipos do backend Rust.
        final parsed = parseFirewallAddressEntries(
          'aa:bb:cc:dd:ee:ff, br, 10.8.0.0/24\n10.0.0.10-10.0.0.20, 203.0.113.5, my-vpn.example.com',
        );
        expect(
          parsed.map((e) => (e.kind, e.value)).toList(),
          <(String, String)>[
            ('mac', 'aa:bb:cc:dd:ee:ff'),
            ('country', 'BR'),
            ('cidr', '10.8.0.0/24'),
            ('range', '10.0.0.10-10.0.0.20'),
            ('ip', '203.0.113.5'),
            ('fqdn', 'my-vpn.example.com'),
          ],
        );
      },
    );

    test(
      'F-13: SSE firewall:snapshot e firewall:target_updated não concedem canApply para não-admin',
      () {
        final container = ProviderContainer();
        addTearDown(container.dispose);

        final notifier = container.read(firewallTargetsProvider.notifier);
        notifier.applySnapshot(<String, dynamic>{
          'targets': <Map<String, dynamic>>[
            <String, dynamic>{
              'id': 1,
              'name': 'srv-debian',
              'targetKind': 'linux_agent',
              'driverKind': 'debian_nftables',
              'status': 'synced',
              'agentPermission': 'write',
              'canApply': true,
            },
          ],
        });
        expect(
          container.read(firewallTargetsProvider).targetById(1)?.canApply,
          isFalse,
        );

        notifier.applyTargetUpdated(<String, dynamic>{
          'id': 1,
          'name': 'srv-debian',
          'targetKind': 'linux_agent',
          'driverKind': 'debian_nftables',
          'status': 'synced',
          'agentPermission': 'write',
          'canApply': true,
        });
        expect(
          container.read(firewallTargetsProvider).targetById(1)?.canApply,
          isFalse,
        );
      },
    );
  });
}
