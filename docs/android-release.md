# Publicação e Atualização Automática do APK Android

O aplicativo Android do NetMonitor é compilado automaticamente pelo GitHub Actions ([`.github/workflows/android-apk.yml`](../.github/workflows/android-apk.yml)), publicado no **GitHub Releases** com checksum SHA-256 e atualizado diretamente dentro do próprio app.

## 0. O que trava uma release

Nenhuma release sai, por nenhum dos caminhos abaixo, sem estas condições:

| Trava | O que é conferido | Quando falha |
| --- | --- | --- |
| **CI verde** | O workflow `CI` (`ci.yaml`) passou **no mesmo commit**. O `require-ci.yml` espera em paralelo com a compilação, por até 3 h | O job `Require CI` fica vermelho e diz o motivo: o CI falhou, não rodou, foi cancelado ou não terminou no prazo. Nada é publicado |
| **Assinatura de release** | Os 4 secrets da seção 2.3 estão cadastrados e o certificado do APK pronto é o da keystore deles | O job `Build Android APK` falha antes de compilar (secret faltando) ou antes de guardar o APK (assinatura errada). Nada é publicado |
| **Código mais novo** | Se a tag já existe, ela é deste commit. Na versão automática da `main`, nenhum push com código veio depois | O job `Publish GitHub Release` recusa e diz qual commit ou run vale. O APK de uma release publicada nunca é trocado pelo de outro commit |

> **Antes do próximo push na `main`, confira os secrets.** Até aqui, sem eles a release saía assinada como debug, só com um aviso; agora ela **falha**. Os quatro são obrigatórios, em **Settings → Secrets and variables → Actions**: `ANDROID_KEYSTORE_BASE64`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS` e `ANDROID_KEY_PASSWORD`. O `GITHUB_TOKEN` é do próprio GitHub e não precisa ser cadastrado.
>
> Se as versões já instaladas saíram assinadas como debug, a primeira release com a chave própria **não instala por cima**: em cada aparelho é preciso desinstalar o app antigo uma vez e entrar de novo.

Casos que não são erro:

- **Dois pushes com código seguidos na `main`**: cada commit roda o seu CI até o fim. O primeiro termina com um aviso, sem release, e o segundo, que contém os dois, gera a dele. Um run que ainda esperava a vez aparece como cancelado.
- **Push de código seguido de um só com documentação**: o de documentação não gera release, e a do primeiro sai normalmente.
- **Dry-run** (`publish_release = false`): não espera o CI e aceita a chave de debug, porque não publica nada.

Para liberar uma release travada pelo CI, repita o run do CI daquele commit (**Actions → CI → Re-run failed jobs**; para uma tag sem CI, **Run workflow** escolhendo a tag) e depois use **Re-run failed jobs** no run da release. Se a `main` já recebeu outro código, o run antigo é recusado de propósito: repita o do commit mais novo. As imagens Docker (`docker-images.yml`) passam pela mesma trava de CI.

Repetir o run das **imagens Docker** de uma versão antiga é seguro, na central e no agente:

- A tag exata (`1.2.3`) só é republicada se for do mesmo commit; de outro, o job falha e nada muda.
- `1.2`, `1` e `latest` só andam para uma versão igual ou maior que a que já têm. Uma correção da série antiga (`1.1.9` depois da `1.2.0`) move só a `1.1`.
- Pré-release publica apenas a própria tag.

## 1. Como publicar uma nova versão

### Automático em cada push na `main` (fluxo padrão)

Todo push na branch `main` que altere `frontend/**` (ou o próprio workflow `.github/workflows/android-apk.yml`) dispara automaticamente o workflow `Android APK`, que:

1. Serializa os pushes na `main` (`concurrency: android-apk-release-main`, `cancel-in-progress: false`) para evitar colisão de tags. Cada tag tem a sua própria fila.
2. Calcula a próxima versão SemVer comparando as tags estáveis existentes (`vMAJOR.MINOR.PATCH`) com `version` em `frontend/pubspec.yaml`:
   - Se o commit `HEAD` já tiver uma tag `v*.*.*`, reutiliza essa tag (execução idempotente).
   - Se já existir tag estável igual ou superior ao `pubspec.yaml` (ex.: última tag `v1.0.1` e `pubspec.yaml` em `1.0.0+1`), incrementa o patch automaticamente (`v1.0.2`, depois `v1.0.3`, ...).
   - Se o `pubspec.yaml` avançar a série (ex.: subir para `1.1.0+1` ou `2.0.0+1`), a próxima release assume `v1.1.0` / `v2.0.0` automaticamente.
3. Calcula `--build-name` (ex.: `1.0.2`) e `--build-number` estritamente crescente (`major * 1000000 + minor * 1000 + patch`, ex.: `1000002`).
4. Espera o CI do commit (seção 0), em paralelo com os próximos passos; a publicação só começa com ele verde.
5. Compila `flutter build apk --release` assinado com a keystore de release e `APP_UPDATE_REPO` apontando para o repositório atual.
6. Gera `netmonitor-<tag>.apk` e `netmonitor-<tag>.apk.sha256` e publica (ou atualiza com `--clobber`) a GitHub Release naquele commit (`--target "$GITHUB_SHA"`), disponibilizando a atualização imediatamente para o auto-updater do app. A release nasce com os arquivos de instalação (compose) da anterior; o `docker-images.yml` os troca pelos novos quando as imagens ficam prontas.

### Por tag Git manual (`vX.Y.Z`)

Tags manuais continuam suportadas (inclusive para pré-lançamentos):

```bash
git tag v1.2.0
git push origin v1.2.0
```

A tag precisa apontar para um commit cujo CI passou. Um commit da `main` já tem o dele; o de outra branch, não (o CI de pull request testa o merge, não o commit): rode **Actions → CI → Run workflow** escolhendo a tag.

> Tags com sufixo de pré-lançamento (ex.: `v1.2.0-rc.1`) são publicadas como **Pre-release** no GitHub e não substituem a versão estável retornada por `/releases/latest`.

### Disparo manual (`workflow_dispatch`)

Na aba **Actions → Android APK → Run workflow**:

- **`publish_release = true` (padrão) e `release_tag` vazia**: incrementa o patch automaticamente e publica uma nova GitHub Release.
- **`release_tag` preenchida** (ex.: `v1.0.2`) com **`publish_release = true`**: compila com essa versão exata e cria/atualiza a GitHub Release correspondente (inclusive promovendo automaticamente caso já exista como *Draft*).
- **`publish_release = false`**: compila apenas o artefato no run (dry-run, usando `release_tag` se informada ou `netmonitor-dev-<sha>.apk`), sem publicar release.

## 2. Configurar a assinatura de release (obrigatório para publicar)

O Android só permite atualizar um aplicativo instalado sem desinstalá-lo quando o APK novo é assinado com a **mesma chave** da versão instalada. Sem os 4 secrets abaixo, a release falha; só o dry-run compila com a chave de debug, para testes. Configuração parcial, keystore inválida ou APK com certificado diferente do da keystore também falham, para impedir a publicação de um APK incompatível. O log mostra só a impressão digital do certificado, que é pública (vai em todo APK); a keystore e as senhas nunca aparecem.

### 2.1 Gerar a keystore (uma única vez)

```bash
keytool -genkeypair -v \
  -keystore netmonitor-release.jks \
  -storetype PKCS12 \
  -keyalg RSA \
  -keysize 2048 \
  -validity 10000 \
  -alias netmonitor-release-key
```

> **Dica de alias**: o pipeline não trafega o nome do APK em outputs de job, então aliases curtos (como `netmonitor`) não quebram o workflow; ainda assim, usar um alias específico como `netmonitor-release-key` evita que o mascarador de segredos do GitHub Actions oculte a palavra `netmonitor` nos logs.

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
| `ANDROID_KEY_ALIAS` | Alias da chave (ex.: `netmonitor-release-key` ou `netmonitor`) |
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
