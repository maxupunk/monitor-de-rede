import 'package:material_ui/material_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:netmonitor_app/core/utils/error_utils.dart';
import 'package:netmonitor_app/features/servers/models/storage_models.dart';
import 'package:netmonitor_app/features/servers/providers/storages_provider.dart';
import 'package:netmonitor_app/features/servers/utils/server_utils.dart';
import 'package:netmonitor_app/shared/widgets/widgets.dart';
import 'package:netmonitor_app/theme/app_theme.dart';

/// Abre o formulário modal de criação/edição de destino de armazenamento.
Future<void> showStorageFormSheet(
  BuildContext context, {
  StorageDestinationDetail? existing,
}) {
  return showAdaptiveFormSheet<void>(
    context: context,
    title: existing == null
        ? 'Novo destino de armazenamento'
        : 'Editar ${existing.name}',
    subtitle: 'Onde as cópias de backup ficam guardadas',
    maxWidth: 700,
    builder: (_) => StorageFormBody(existing: existing),
  );
}

class StorageFormBody extends ConsumerStatefulWidget {
  const StorageFormBody({super.key, this.existing});
  final StorageDestinationDetail? existing;

  @override
  ConsumerState<StorageFormBody> createState() => _StorageFormBodyState();
}

class _StorageFormBodyState extends ConsumerState<StorageFormBody> {
  late String _provider;
  late final TextEditingController _nameCtrl;
  late final TextEditingController _basePathCtrl;
  late final TextEditingController _hostCtrl;
  late final TextEditingController _portCtrl;
  late final TextEditingController _usernameCtrl;
  late final TextEditingController _passwordCtrl;
  late final TextEditingController _privateKeyCtrl;
  late final TextEditingController _passphraseCtrl;
  late final TextEditingController _endpointCtrl;
  late final TextEditingController _bucketCtrl;
  late final TextEditingController _regionCtrl;
  late final TextEditingController _accessKeyCtrl;
  late final TextEditingController _secretKeyCtrl;
  late final TextEditingController _prefixCtrl;
  late final TextEditingController _gcsJsonCtrl;
  late final TextEditingController _azureConnCtrl;
  late final TextEditingController _azureContainerCtrl;

  String _sftpAuthMode = 'password'; // 'password' | 'key'
  String? _hostKeyFingerprint;
  bool _testing = false;
  bool _testFailed = false;
  String? _testMessage;
  String? _testedText;
  bool _saving = false;
  String? _error;

  @override
  void initState() {
    super.initState();
    final e = widget.existing;
    final cfg = e?.config ?? const <String, dynamic>{};
    _provider = e?.provider ?? 'local';
    _hostKeyFingerprint = cfg['hostKeyFingerprint'] as String?;
    if (e != null && e.secretsSet.contains('privateKey')) {
      _sftpAuthMode = 'key';
    }

    _nameCtrl = TextEditingController(text: e?.name ?? '');
    _basePathCtrl = TextEditingController(
      text: (cfg['basePath'] as String?) ?? '',
    );
    _hostCtrl = TextEditingController(text: (cfg['host'] as String?) ?? '');
    _portCtrl = TextEditingController(text: (cfg['port'] ?? 22).toString());
    _usernameCtrl = TextEditingController(
      text: (cfg['username'] as String?) ?? '',
    );
    _passwordCtrl = TextEditingController();
    _privateKeyCtrl = TextEditingController();
    _passphraseCtrl = TextEditingController();
    _endpointCtrl = TextEditingController(
      text: (cfg['endpoint'] as String?) ?? '',
    );
    _bucketCtrl = TextEditingController(text: (cfg['bucket'] as String?) ?? '');
    _regionCtrl = TextEditingController(
      text: (cfg['region'] as String?) ?? 'us-east-1',
    );
    _accessKeyCtrl = TextEditingController(
      text: (cfg['accessKeyId'] as String?) ?? '',
    );
    _secretKeyCtrl = TextEditingController();
    _prefixCtrl = TextEditingController(text: (cfg['prefix'] as String?) ?? '');
    _gcsJsonCtrl = TextEditingController();
    _azureConnCtrl = TextEditingController();
    _azureContainerCtrl = TextEditingController(
      text: (cfg['container'] as String?) ?? '',
    );
    for (final c in _connectionFields) {
      c.addListener(_forgetTest);
    }
  }

  /// Tudo o que muda o resultado do teste (o nome do destino, não).
  List<TextEditingController> get _connectionFields => <TextEditingController>[
    _basePathCtrl,
    _hostCtrl,
    _portCtrl,
    _usernameCtrl,
    _passwordCtrl,
    _privateKeyCtrl,
    _passphraseCtrl,
    _endpointCtrl,
    _bucketCtrl,
    _regionCtrl,
    _accessKeyCtrl,
    _secretKeyCtrl,
    _prefixCtrl,
    _gcsJsonCtrl,
    _azureConnCtrl,
    _azureContainerCtrl,
  ];

  String get _connectionText => _connectionFields.map((c) => c.text).join('\n');

  /// O resultado do teste vale para o que foi testado: mudou um campo, sai.
  void _forgetTest() {
    // O controlador também avisa quando só o cursor se move.
    if (_testedText == null || _testedText == _connectionText) return;
    _testedText = null;
    setState(() {
      _testMessage = null;
      _testFailed = false;
    });
  }

  /// O endereço SFTP digitado ainda é o do destino salvo.
  bool get _sameSftpServer {
    final saved = widget.existing?.config ?? const <String, dynamic>{};
    return _hostCtrl.text.trim().toLowerCase() ==
            (saved['host'] as String?)?.trim().toLowerCase() &&
        _portCtrl.text.trim() == (saved['port'] ?? 22).toString();
  }

  /// A identidade fixada é daquele endereço: apontar para outro servidor
  /// recomeça do zero, e voltar ao original a recupera.
  void _syncPinnedIdentity() {
    final saved = widget.existing?.config ?? const <String, dynamic>{};
    setState(() {
      _hostKeyFingerprint = _sameSftpServer
          ? saved['hostKeyFingerprint'] as String?
          : null;
    });
  }

  /// O primeiro campo obrigatório que falta, ou nulo.
  String? _missingFieldError() {
    bool blank(TextEditingController c) => c.text.trim().isEmpty;
    bool noSecret(TextEditingController c, String field) =>
        blank(c) && _secretHint(field) == null;
    switch (storageProviderInfo(_provider).configType) {
      case 'sftp':
        final port = int.tryParse(_portCtrl.text.trim());
        if (blank(_hostCtrl)) return 'Informe o host do servidor SFTP.';
        if (port == null || port < 1 || port > 65535) {
          return 'A porta deve ficar entre 1 e 65535.';
        }
        if (blank(_usernameCtrl)) return 'Informe o usuário SSH.';
        if (_sftpAuthMode == 'password'
            ? noSecret(_passwordCtrl, 'password')
            : noSecret(_privateKeyCtrl, 'privateKey')) {
          return _sftpAuthMode == 'password'
              ? 'Informe a senha SSH.'
              : 'Informe a chave privada SSH.';
        }
      case 's3':
        if (_provider != 'aws_s3' && blank(_endpointCtrl)) {
          return 'Informe o endpoint do serviço.';
        }
        if (blank(_bucketCtrl)) return 'Informe o bucket.';
        if (blank(_accessKeyCtrl)) return 'Informe a Access Key ID.';
        if (noSecret(_secretKeyCtrl, 'secretAccessKey')) {
          return 'Informe a Secret Access Key.';
        }
      case 'gcs':
        if (blank(_bucketCtrl)) return 'Informe o bucket.';
        if (noSecret(_gcsJsonCtrl, 'credentialsJson')) {
          return 'Cole o JSON da conta de serviço.';
        }
      case 'azure_blob':
        if (blank(_azureContainerCtrl)) return 'Informe o container.';
        if (noSecret(_azureConnCtrl, 'connectionString')) {
          return 'Informe a connection string.';
        }
    }
    return null;
  }

  @override
  void dispose() {
    for (final c in <TextEditingController>[_nameCtrl, ..._connectionFields]) {
      c.dispose();
    }
    super.dispose();
  }

  Map<String, dynamic> _buildConfig() {
    // Opções sem campo nesta tela: vão junto, senão editar as apagaria.
    final saved = widget.existing?.config ?? const <String, dynamic>{};
    final configType = storageProviderInfo(_provider).configType;
    switch (configType) {
      case 'local':
        return <String, dynamic>{
          'type': 'local',
          'basePath': _basePathCtrl.text.trim(),
        };
      case 'sftp':
        return <String, dynamic>{
          'type': 'sftp',
          'host': _hostCtrl.text.trim(),
          'port': int.tryParse(_portCtrl.text.trim()) ?? 22,
          'username': _usernameCtrl.text.trim(),
          if (_sftpAuthMode == 'password' && _passwordCtrl.text.isNotEmpty)
            'password': _passwordCtrl.text,
          if (_sftpAuthMode == 'key' && _privateKeyCtrl.text.isNotEmpty)
            'privateKey': _privateKeyCtrl.text,
          if (_sftpAuthMode == 'key' && _passphraseCtrl.text.isNotEmpty)
            'passphrase': _passphraseCtrl.text,
          'basePath': _basePathCtrl.text.trim(),
          if (_hostKeyFingerprint != null && _hostKeyFingerprint!.isNotEmpty)
            'hostKeyFingerprint': _hostKeyFingerprint,
        };
      case 's3':
        return <String, dynamic>{
          'type': 's3',
          if (_provider != 'aws_s3' && _endpointCtrl.text.trim().isNotEmpty)
            'endpoint': _endpointCtrl.text.trim(),
          'bucket': _bucketCtrl.text.trim(),
          if (_provider != 'cloudflare_r2' &&
              _regionCtrl.text.trim().isNotEmpty)
            'region': _regionCtrl.text.trim(),
          'accessKeyId': _accessKeyCtrl.text.trim(),
          if (_secretKeyCtrl.text.isNotEmpty)
            'secretAccessKey': _secretKeyCtrl.text,
          'forcePathStyle': ?saved['forcePathStyle'],
          if (_prefixCtrl.text.trim().isNotEmpty)
            'prefix': _prefixCtrl.text.trim(),
        };
      case 'gcs':
        return <String, dynamic>{
          'type': 'gcs',
          'bucket': _bucketCtrl.text.trim(),
          'projectId': ?saved['projectId'],
          if (_gcsJsonCtrl.text.trim().isNotEmpty)
            'credentialsJson': _gcsJsonCtrl.text.trim(),
          if (_prefixCtrl.text.trim().isNotEmpty)
            'prefix': _prefixCtrl.text.trim(),
        };
      case 'azure_blob':
      default:
        return <String, dynamic>{
          'type': 'azure_blob',
          if (_azureConnCtrl.text.trim().isNotEmpty)
            'connectionString': _azureConnCtrl.text.trim(),
          'container': _azureContainerCtrl.text.trim(),
          if (_prefixCtrl.text.trim().isNotEmpty)
            'prefix': _prefixCtrl.text.trim(),
        };
    }
  }

  String? _localPathValidationError() {
    final configType = storageProviderInfo(_provider).configType;
    if (configType != 'local') return null;
    final rawRoot = ref.read(storagesProvider).meta?.localRoot ?? 'storage';
    final root = formatLocalStorageRoot(rawRoot);
    return validateLocalBasePath(_basePathCtrl.text, rootLabel: root.label);
  }

  Future<void> _test() async {
    final localError = _localPathValidationError();
    if (localError != null) {
      setState(() {
        _error = null;
        _testMessage = null;
      });
      return;
    }
    final missing = _missingFieldError();
    if (missing != null) {
      setState(() => _error = missing);
      return;
    }
    setState(() {
      _testing = true;
      _testedText = _connectionText;
      _testFailed = false;
      _error = null;
      _testMessage = null;
    });
    try {
      final resp = await ref
          .read(storagesProvider.notifier)
          .testDraft(
            id: widget.existing?.id,
            provider: _provider,
            config: _buildConfig(),
          );
      if (!mounted) return;
      setState(() {
        _testing = false;
        // Um campo mudou durante o teste: o resultado já não vale.
        if (_testedText == null) return;
        _testFailed = !resp.ok;
        _testMessage = resp.message;
        // Trocar uma identidade já fixada é decisão de quem opera.
        if ((_hostKeyFingerprint ?? '').isEmpty) {
          _hostKeyFingerprint = resp.hostKeyFingerprint;
        }
      });
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _testing = false;
        _testFailed = true;
        _error = describeError(err, fallback: 'Falha ao testar destino.');
      });
    }
  }

  Future<void> _save() async {
    if (_nameCtrl.text.trim().isEmpty) {
      setState(() => _error = 'Informe um nome para o destino.');
      return;
    }
    final localError = _localPathValidationError();
    if (localError != null) {
      setState(() => _error = null);
      return;
    }
    final missing = _missingFieldError();
    if (missing != null) {
      setState(() => _error = missing);
      return;
    }
    setState(() {
      _saving = true;
      _error = null;
    });
    try {
      await ref
          .read(storagesProvider.notifier)
          .save(
            widget.existing?.id,
            StorageDestinationInput(
              name: _nameCtrl.text.trim(),
              provider: _provider,
              config: _buildConfig(),
            ),
          );
      if (!mounted) return;
      final messenger = ScaffoldMessenger.of(context);
      Navigator.of(context).pop();
      messenger.showSnackBar(
        SnackBar(content: Text('Destino ${_nameCtrl.text.trim()} salvo.')),
      );
    } catch (err) {
      if (!mounted) return;
      setState(() {
        _saving = false;
        _error = describeError(err, fallback: 'Erro ao salvar destino.');
      });
    }
  }

  String? _secretHint(String field) {
    // A senha gravada não é enviada a outro servidor.
    if (field == 'password' &&
        widget.existing?.provider == 'sftp' &&
        !_sameSftpServer) {
      return null;
    }
    final secretsSet = widget.existing?.secretsSet ?? const <String>[];
    return secretsSet.contains(field)
        ? 'Já cadastrada — deixe em branco para manter'
        : null;
  }

  List<Widget> _buildProviderFields(String configType, String localRoot) {
    final root = formatLocalStorageRoot(localRoot);
    final localPathError = configType == 'local'
        ? validateLocalBasePath(_basePathCtrl.text, rootLabel: root.label)
        : null;

    return switch (configType) {
      'local' => <Widget>[
        TextField(
          controller: _basePathCtrl,
          onChanged: (_) => setState(() => _error = null),
          decoration: InputDecoration(
            labelText: 'Subpasta dentro de ${root.label}',
            floatingLabelBehavior: FloatingLabelBehavior.always,
            prefixText: root.prefix,
            hintText: 'ex.: databases-local',
            helperText:
                'Opcional — deixe em branco para salvar direto em ${root.label}.',
            errorText: localPathError,
          ),
        ),
      ],
      'sftp' => _buildSftpFields(),
      's3' => _buildS3Fields(),
      'gcs' => <Widget>[
        TextField(
          controller: _bucketCtrl,
          decoration: const InputDecoration(labelText: 'Bucket GCS'),
        ),
        const SizedBox(height: 10),
        TextField(
          controller: _gcsJsonCtrl,
          maxLines: 5,
          decoration: InputDecoration(
            labelText: 'JSON da conta de serviço',
            helperText: _secretHint('credentialsJson'),
          ),
        ),
        const SizedBox(height: 10),
        TextField(
          controller: _prefixCtrl,
          decoration: const InputDecoration(labelText: 'Prefixo (opcional)'),
        ),
      ],
      _ => <Widget>[
        TextField(
          controller: _azureContainerCtrl,
          decoration: const InputDecoration(labelText: 'Container Azure'),
        ),
        const SizedBox(height: 10),
        TextField(
          controller: _azureConnCtrl,
          obscureText: true,
          decoration: InputDecoration(
            labelText: 'Connection String',
            helperText: _secretHint('connectionString'),
          ),
        ),
        const SizedBox(height: 10),
        TextField(
          controller: _prefixCtrl,
          decoration: const InputDecoration(labelText: 'Prefixo (opcional)'),
        ),
      ],
    };
  }

  List<Widget> _buildSftpFields() {
    return <Widget>[
      ResponsiveFieldRow(
        breakpoint: 480,
        spacing: 10,
        runSpacing: 10,
        children: <Widget>[
          TextField(
            controller: _hostCtrl,
            onChanged: (_) => _syncPinnedIdentity(),
            decoration: const InputDecoration(labelText: 'Host SFTP / SSH'),
          ),
          TextField(
            controller: _portCtrl,
            onChanged: (_) => _syncPinnedIdentity(),
            keyboardType: TextInputType.number,
            decoration: const InputDecoration(labelText: 'Porta'),
          ),
        ],
      ),
      const SizedBox(height: 10),
      TextField(
        controller: _usernameCtrl,
        decoration: const InputDecoration(labelText: 'Usuário SSH'),
      ),
      const SizedBox(height: 10),
      SegmentedButton<String>(
        showSelectedIcon: false,
        style: SegmentedButton.styleFrom(
          visualDensity: VisualDensity.compact,
          padding: const EdgeInsets.symmetric(horizontal: 10),
        ),
        segments: const <ButtonSegment<String>>[
          ButtonSegment<String>(
            value: 'password',
            label: Text('Senha', maxLines: 1, softWrap: false),
          ),
          ButtonSegment<String>(
            value: 'key',
            label: Text('Chave SSH', maxLines: 1, softWrap: false),
          ),
        ],
        selected: <String>{_sftpAuthMode},
        onSelectionChanged: (set) => setState(() => _sftpAuthMode = set.first),
      ),
      const SizedBox(height: 10),
      if (_sftpAuthMode == 'password')
        TextField(
          controller: _passwordCtrl,
          obscureText: true,
          decoration: InputDecoration(
            labelText: 'Senha SSH',
            helperText:
                _secretHint('password') ??
                (widget.existing == null
                    ? null
                    : 'O servidor mudou: informe a senha dele'),
          ),
        )
      else ...<Widget>[
        TextField(
          controller: _privateKeyCtrl,
          maxLines: 4,
          decoration: InputDecoration(
            labelText: 'Chave privada PEM',
            helperText: _secretHint('privateKey'),
          ),
        ),
        const SizedBox(height: 10),
        TextField(
          controller: _passphraseCtrl,
          obscureText: true,
          decoration: InputDecoration(
            labelText: 'Passphrase (opcional)',
            helperText: _secretHint('passphrase'),
          ),
        ),
      ],
      const SizedBox(height: 10),
      TextField(
        controller: _basePathCtrl,
        decoration: const InputDecoration(labelText: 'Pasta remota'),
      ),
      if (_hostKeyFingerprint != null &&
          _hostKeyFingerprint!.isNotEmpty) ...<Widget>[
        const SizedBox(height: 10),
        NestedPanel(
          tone: SemanticTone.info,
          child: Wrap(
            spacing: 8,
            runSpacing: 6,
            alignment: WrapAlignment.spaceBetween,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: <Widget>[
              const Text(
                'Identidade do servidor conferida a cada conexão. Se ela '
                'mudar, o backup para até você aceitar a nova.',
              ),
              Text(
                _hostKeyFingerprint!,
                style: const TextStyle(fontFamily: 'monospace', fontSize: 12),
              ),
              TextButton(
                onPressed: () => setState(() => _hostKeyFingerprint = null),
                child: const Text('Aceitar nova identidade'),
              ),
            ],
          ),
        ),
      ],
    ];
  }

  List<Widget> _buildS3Fields() {
    return <Widget>[
      if (_provider != 'aws_s3') ...<Widget>[
        TextField(
          controller: _endpointCtrl,
          decoration: const InputDecoration(
            labelText: 'Endpoint URL',
            hintText: 'https://s3.exemplo.com',
          ),
        ),
        const SizedBox(height: 10),
      ],
      TextField(
        controller: _bucketCtrl,
        decoration: const InputDecoration(labelText: 'Bucket'),
      ),
      const SizedBox(height: 10),
      if (_provider != 'cloudflare_r2') ...<Widget>[
        TextField(
          controller: _regionCtrl,
          decoration: const InputDecoration(labelText: 'Região'),
        ),
        const SizedBox(height: 10),
      ],
      TextField(
        controller: _accessKeyCtrl,
        decoration: const InputDecoration(labelText: 'Access Key ID'),
      ),
      const SizedBox(height: 10),
      TextField(
        controller: _secretKeyCtrl,
        obscureText: true,
        decoration: InputDecoration(
          labelText: 'Secret Access Key',
          helperText: _secretHint('secretAccessKey'),
        ),
      ),
      const SizedBox(height: 10),
      TextField(
        controller: _prefixCtrl,
        decoration: const InputDecoration(labelText: 'Prefixo (opcional)'),
      ),
    ];
  }

  @override
  Widget build(BuildContext context) {
    final localRoot = ref.watch(storagesProvider).meta?.localRoot ?? 'storage/';
    final configType = storageProviderInfo(_provider).configType;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        if (widget.existing == null) ...<Widget>[
          Text(
            'Provedor de armazenamento',
            style: context.textTheme.titleSmall?.copyWith(
              fontWeight: FontWeight.w700,
            ),
          ),
          const SizedBox(height: 8),
          Wrap(
            spacing: 8,
            runSpacing: 8,
            children: storageProvidersCatalog
                .map((info) {
                  return ChoiceChip(
                    selected: _provider == info.value,
                    avatar: Icon(info.icon, size: 16),
                    label: Text(info.label),
                    onSelected: (_) => setState(() {
                      _provider = info.value;
                      _testMessage = null;
                      _testFailed = false;
                      _error = null;
                    }),
                  );
                })
                .toList(growable: false),
          ),
          const SizedBox(height: 14),
        ],

        TextField(
          controller: _nameCtrl,
          decoration: const InputDecoration(labelText: 'Nome do destino'),
        ),
        const SizedBox(height: 12),

        ..._buildProviderFields(configType, localRoot),

        if (_testMessage != null) ...<Widget>[
          const SizedBox(height: 12),
          NestedPanel(
            tone: _testFailed ? SemanticTone.warning : SemanticTone.success,
            child: Text(_testMessage!),
          ),
        ],
        if (_error != null) ...<Widget>[
          const SizedBox(height: 12),
          NestedPanel(tone: SemanticTone.error, child: Text(_error!)),
        ],
        const SizedBox(height: 16),
        Wrap(
          spacing: 8,
          runSpacing: 8,
          alignment: WrapAlignment.end,
          children: <Widget>[
            OutlinedButton.icon(
              onPressed: _testing ? null : _test,
              icon: _testing
                  ? const SizedBox(
                      width: 16,
                      height: 16,
                      child: CircularProgressIndicator(strokeWidth: 2),
                    )
                  : const Icon(Icons.network_check),
              label: const Text('Testar conexão'),
            ),
            FilledButton.icon(
              onPressed: _saving ? null : _save,
              icon: _saving
                  ? const SizedBox(
                      width: 16,
                      height: 16,
                      child: CircularProgressIndicator(strokeWidth: 2),
                    )
                  : Icon(
                      _testFailed ? Icons.warning_amber_rounded : Icons.save,
                    ),
              label: Text(
                _saving
                    ? 'Salvando...'
                    : (_testFailed ? 'Salvar mesmo assim' : 'Salvar destino'),
              ),
            ),
          ],
        ),
      ],
    );
  }
}
