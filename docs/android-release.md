# Publicação e Atualização Automática do APK Android

O aplicativo Android do NetMonitor é compilado automaticamente pelo GitHub Actions ([`.github/workflows/android-apk.yml`](../.github/workflows/android-apk.yml)), publicado no **GitHub Releases** com checksum SHA-256 e atualizado diretamente dentro do próprio app.

## 1. Como publicar uma nova versão

### Por tag Git (fluxo padrão)

Crie e envie uma tag SemVer no formato `vX.Y.Z`:

```bash
git tag v1.0.2
git push origin v1.0.2
```

O workflow `Android APK` faz automaticamente:

1. Calcula `--build-name` (ex.: `1.0.2`) e `--build-number` estritamente crescente (`major * 1000000 + minor * 1000 + patch`, ex.: `1000002`).
2. Compila `flutter build apk --release` apontando `APP_UPDATE_REPO` para o repositório atual.
3. Gera `netmonitor-v1.0.2.apk` e `netmonitor-v1.0.2.apk.sha256`.
4. Publica (ou atualiza com `--clobber`) a GitHub Release `v1.0.2` com ambos os arquivos e notas de release geradas automaticamente.

> Tags com sufixo de pré-lançamento (ex.: `v1.1.0-rc.1`) são publicadas como **Pre-release** no GitHub e não substituem a versão estável retornada por `/releases/latest`.

### Disparo manual (`workflow_dispatch`)

Na aba **Actions → Android APK → Run workflow**:

- **Sem `release_tag`**: compila o APK a partir da branch selecionada e disponibiliza `netmonitor-dev-<sha>.apk` + `.sha256` como artefato do run (sem criar release).
- **Com `release_tag`** (ex.: `v1.0.2`): compila com essa versão e cria/atualiza a GitHub Release correspondente.

Em pushes na branch `main` que alterem `frontend/**` ou o próprio workflow, o APK também é compilado e salvo como artefato para validação contínua.

## 2. Configurar a assinatura de release (obrigatório para atualização in-place)

O Android só permite atualizar um aplicativo instalado sem desinstalá-lo quando o APK novo é assinado com a **mesma chave** da versão instalada. Se os secrets abaixo não estiverem configurados, o workflow conclui com aviso usando a chave de debug (útil para testes, mas inadequado para distribuição).

### 2.1 Gerar a keystore (uma única vez)

```bash
keytool -genkeypair -v \
  -keystore netmonitor-release.jks \
  -keyalg RSA \
  -keysize 2048 \
  -validity 10000 \
  -alias netmonitor
```

Guarde o arquivo `netmonitor-release.jks` e as senhas em local seguro (cofre de senhas). **Nunca faça commit da keystore nem do `key.properties` no repositório** (ambos já estão no `.gitignore`).

### 2.2 Codificar a keystore em Base64

- **Linux / macOS**:
  ```bash
  base64 -w 0 netmonitor-release.jks
  ```
- **Windows (PowerShell)**:
  ```powershell
  [Convert]::ToBase64String([IO.File]::ReadAllBytes("netmonitor-release.jks")) | Set-Clipboard
  ```

### 2.3 Cadastrar os 4 GitHub Secrets

Em **Settings → Secrets and variables → Actions → New repository secret**, adicione:

| Secret | Descrição |
| --- | --- |
| `ANDROID_KEYSTORE_BASE64` | Conteúdo do arquivo `.jks` codificado em Base64 |
| `ANDROID_KEYSTORE_PASSWORD` | Senha da keystore (`storePassword`) |
| `ANDROID_KEY_ALIAS` | Alias da chave (ex.: `netmonitor`) |
| `ANDROID_KEY_PASSWORD` | Senha da chave privada (`keyPassword`) |

### 2.4 Assinatura em builds locais (opcional)

Para gerar um APK assinado localmente sem variáveis de ambiente, crie `frontend/android/key.properties` (ignorado pelo Git):

```properties
storeFile=/caminho/absoluto/para/netmonitor-release.jks
storePassword=SENHA_DA_KEYSTORE
keyAlias=netmonitor
keyPassword=SENHA_DA_CHAVE
```

O `frontend/android/app/build.gradle.kts` prioriza `key.properties`, depois as variáveis de ambiente (`ANDROID_KEYSTORE_PATH`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS`, `ANDROID_KEY_PASSWORD`), e cai para `debug` quando nenhuma estiver configurada.

## 3. Como funciona a atualização automática no app

1. **Verificação silenciosa**: ao iniciar o app ou retornar ao primeiro plano no Android, o cliente consulta `GET https://api.github.com/repos/<dono>/<repo>/releases/latest` (respeitando o intervalo mínimo de 6 horas em cache local, sem polling contínuo). Também é possível verificar manualmente em **Configurações → Sistema → Atualização do aplicativo**.
2. **Comparação de versão**: compara a tag mais recente com a versão instalada (`versionName`/`versionCode` lidos via canal nativo `com.netmonitor.app/updater`). Se houver versão mais nova, exibe o banner discreto no topo e o diálogo com notas de release e tamanho do arquivo.
3. **Download e integridade**: baixa o `.apk` diretamente para o cache privado do app (`apk_updates/`) com barra de progresso e cancelamento, e valida o **SHA-256** nativamente antes de instalar (usando o campo `digest` da API do GitHub ou o arquivo `.sha256` anexo).
4. **Permissão e instalação**: no Android 8+, caso a permissão *Instalar apps desconhecidos* ainda não tenha sido concedida ao NetMonitor, o app direciona para a tela de configuração do sistema e retoma a instalação automaticamente ao voltar. Em seguida, entrega o APK ao instalador nativo do Android via `FileProvider` dedicado (`${applicationId}.apk_update_provider`).

> **Repositório público**: a consulta à API de GitHub Releases feita pelo app é anônima e requer que o repositório seja público para que os dispositivos recebam atualizações automaticamente.
