import 'package:flutter_test/flutter_test.dart';
import 'package:netmonitor_app/core/update/app_update_models.dart';
import 'package:netmonitor_app/core/update/app_version.dart';

void main() {
  group('AppVersion', () {
    test(
      'faz parsing de versões válidas com v, pre-release e build metadata',
      () {
        final v1 = AppVersion.tryParse('v1.2.3');
        expect(v1, isNotNull);
        expect(v1!.major, 1);
        expect(v1.minor, 2);
        expect(v1.patch, 3);
        expect(v1.preRelease, isEmpty);
        expect(v1.buildMetadata, isNull);
        expect(v1.tag, 'v1.2.3');

        final v2 = AppVersion.tryParse('1.2.3+45');
        expect(v2, isNotNull);
        expect(v2!.buildMetadata, '45');
        expect(v2.normalized, '1.2.3');
        expect(v2.toString(), '1.2.3+45');

        final v3 = AppVersion.tryParse('V2.0.1-rc.1+build.9');
        expect(v3, isNotNull);
        expect(v3!.isPreRelease, isTrue);
        expect(v3.preRelease, <String>['rc', '1']);
        expect(v3.buildMetadata, 'build.9');
        expect(v3.tag, 'v2.0.1-rc.1');

        final vShort = AppVersion.tryParse('1.4');
        expect(vShort, isNotNull);
        expect(vShort!.normalized, '1.4.0');
      },
    );

    test('rejeita strings inválidas', () {
      const invalid = <String>[
        '',
        '   ',
        'v',
        'abc',
        '1',
        '1.2.3.4',
        '1.-2.3',
        '1.2.3-',
        '1.2.3+',
        '1.2.3-rc..1',
      ];
      for (final raw in invalid) {
        expect(AppVersion.tryParse(raw), isNull, reason: 'input: "$raw"');
      }
    });

    test('ordena versões seguindo SemVer 2.0.0', () {
      final ordered = <String>[
        '1.0.0-1',
        '1.0.0-alpha',
        '1.0.0-alpha.1',
        '1.0.0-alpha.beta',
        '1.0.0-beta',
        '1.0.0-beta.2',
        '1.0.0-beta.11',
        '1.0.0-rc.1',
        '1.0.0',
        '1.0.1',
        '1.1.0',
        '2.0.0',
      ].map((s) => AppVersion.tryParse(s)!).toList();

      for (var i = 0; i < ordered.length - 1; i++) {
        expect(
          ordered[i + 1].isNewerThan(ordered[i]),
          isTrue,
          reason: '${ordered[i + 1]} deve ser maior que ${ordered[i]}',
        );
        expect(ordered[i] < ordered[i + 1], isTrue);
      }

      // Build metadata não altera precedência SemVer.
      final buildA = AppVersion.tryParse('1.2.0+10')!;
      final buildB = AppVersion.tryParse('1.2.0+20')!;
      expect(buildA.compareTo(buildB), 0);
      expect(buildB.isNewerThan(buildA), isFalse);
    });
  });

  group('AppUpdateRelease parsing', () {
    const validHash =
        '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef';

    test('prefere netmonitor-*.apk e lê digest nativo + .sha256', () {
      final release = AppUpdateRelease.tryFromGitHubJson(<String, dynamic>{
        'tag_name': 'v1.2.0',
        'name': 'NetMonitor v1.2.0',
        'body': '## Novidades\n- Auto-update',
        'html_url':
            'https://github.com/maxupunk/monitor-de-rede/releases/tag/v1.2.0',
        'published_at': '2026-12-05T18:00:00Z',
        'draft': false,
        'assets': <Map<String, dynamic>>[
          <String, dynamic>{
            'name': 'other-debug.apk',
            'size': 1234,
            'browser_download_url': 'https://example.test/other.apk',
          },
          <String, dynamic>{
            'name': 'netmonitor-v1.2.0.apk',
            'size': 25165824,
            'digest': 'sha256:${validHash.toUpperCase()}',
            'browser_download_url':
                'https://example.test/netmonitor-v1.2.0.apk',
          },
          <String, dynamic>{
            'name': 'netmonitor-v1.2.0.apk.sha256',
            'size': 88,
            'browser_download_url':
                'https://example.test/netmonitor-v1.2.0.apk.sha256',
          },
        ],
      });

      expect(release, isNotNull);
      expect(release!.tagName, 'v1.2.0');
      expect(release.version.normalized, '1.2.0');
      expect(release.apkAssetName, 'netmonitor-v1.2.0.apk');
      expect(release.apkSizeBytes, 25165824);
      expect(release.sha256, validHash);
      expect(
        release.sha256AssetUrl,
        'https://example.test/netmonitor-v1.2.0.apk.sha256',
      );
      expect(release.hasChecksumSource, isTrue);
    });

    test(
      'usa fallback para qualquer .apk quando não há prefixo netmonitor-',
      () {
        final release = AppUpdateRelease.tryFromGitHubJson(<String, dynamic>{
          'tag_name': 'v1.0.5',
          'assets': <Map<String, dynamic>>[
            <String, dynamic>{
              'name': 'app-release.apk',
              'size': 1024,
              'browser_download_url': 'https://example.test/app-release.apk',
            },
          ],
        });
        expect(release, isNotNull);
        expect(release!.apkAssetName, 'app-release.apk');
        expect(release.sha256, isNull);
      },
    );

    test(
      'ignora release rascunho, pré-release, URL não-HTTPS ou sem asset .apk',
      () {
        expect(
          AppUpdateRelease.tryFromGitHubJson(<String, dynamic>{
            'tag_name': 'v1.0.5',
            'draft': true,
            'assets': <Map<String, dynamic>>[
              <String, dynamic>{
                'name': 'netmonitor-v1.0.5.apk',
                'browser_download_url': 'https://example.test/a.apk',
              },
            ],
          }),
          isNull,
        );

        expect(
          AppUpdateRelease.tryFromGitHubJson(<String, dynamic>{
            'tag_name': 'v1.0.5-rc.1',
            'prerelease': true,
            'assets': <Map<String, dynamic>>[
              <String, dynamic>{
                'name': 'netmonitor-v1.0.5-rc.1.apk',
                'browser_download_url': 'https://example.test/a.apk',
              },
            ],
          }),
          isNull,
        );

        expect(
          AppUpdateRelease.tryFromGitHubJson(<String, dynamic>{
            'tag_name': 'v1.0.5',
            'assets': <Map<String, dynamic>>[
              <String, dynamic>{
                'name': 'netmonitor-v1.0.5.apk',
                'browser_download_url': 'http://insecure.example.test/a.apk',
              },
            ],
          }),
          isNull,
        );

        final withInsecureChecksum = AppUpdateRelease.tryFromGitHubJson(
          <String, dynamic>{
            'tag_name': 'v1.0.5',
            'html_url': 'http://insecure.example.test/release',
            'assets': <Map<String, dynamic>>[
              <String, dynamic>{
                'name': 'netmonitor-v1.0.5.apk',
                'browser_download_url':
                    'https://example.test/netmonitor-v1.0.5.apk',
              },
              <String, dynamic>{
                'name': 'netmonitor-v1.0.5.apk.sha256',
                'browser_download_url':
                    'http://insecure.example.test/netmonitor-v1.0.5.apk.sha256',
              },
            ],
          },
        );
        expect(withInsecureChecksum, isNotNull);
        expect(withInsecureChecksum!.sha256AssetUrl, isNull);
        expect(withInsecureChecksum.htmlUrl, isEmpty);

        expect(
          AppUpdateRelease.tryFromGitHubJson(<String, dynamic>{
            'tag_name': 'v1.0.5',
            'assets': <Map<String, dynamic>>[
              <String, dynamic>{
                'name': 'checksums.txt',
                'browser_download_url': 'https://example.test/checksums.txt',
              },
            ],
          }),
          isNull,
        );
      },
    );

    test(
      'parseSha256Text extrai hash de sha256sum e formato digest com espaços',
      () {
        expect(
          AppUpdateRelease.parseSha256Text(
            '${validHash.toUpperCase()}  netmonitor-v1.2.0.apk\n',
          ),
          validHash,
        );
        expect(
          AppUpdateRelease.parseSha256Text('sha256:$validHash'),
          validHash,
        );
        expect(
          AppUpdateRelease.parseSha256Text(
            'SHA256:   $validHash  netmonitor.apk',
          ),
          validHash,
        );
        expect(AppUpdateRelease.parseSha256Text('not-a-hash'), isNull);
        expect(AppUpdateRelease.parseSha256Text(''), isNull);
      },
    );
  });
}
