# Imagem única do NetMonitor: SPA, API, scheduler e WireGuard.
#
# O que antes eram oito containers cabe aqui porque quase nada daquilo era
# separação de verdade — era o mesmo binário com comandos diferentes, mais um
# nginx para servir arquivos estáticos e reescrever `/api`. O que sobrou de
# processo separado é o único que precisa mesmo: o watcher do WireGuard, que
# roda como root enquanto a aplicação roda como `app`.
#
# Três decisões estão materializadas aqui:
#
# * **SPIKE-03 (ICMP)** — a imagem não recebe `CAP_NET_RAW`. O ping usa socket
#   ICMP `SOCK_DGRAM`, liberado por `sysctl net.ipv4.ping_group_range`
#   (aplicado no compose: sysctl é runtime do namespace de rede, não da
#   imagem). Ver `docs/adr/003-icmp-dgram.md`.
# * **Usuário não-root** — a aplicação roda como `app`, sem capability alguma.
#   O `NET_ADMIN` que o compose concede fica com o watcher, no processo de
#   root; o `--inh-caps=-all` do entrypoint garante que ele não vaze para a
#   aplicação. A fronteira do §7 do AGENTS.md continua de pé: o processo da API
#   não executa `wg` — ele escreve `wg0.conf` e lê `wg0.status`.
# * **Estáticos pré-comprimidos** — o `.gz` de cada arquivo é gerado aqui, no
#   build. Servir o mesmo byte comprimido a cada request custaria CPU para
#   produzir sempre o mesmo resultado.

# ------------------------------------------------------------------- web ----
# O Flutter entra na versão exata de `environment.flutter` do `pubspec.yaml` —
# a mesma do CI e do ambiente local. Uma imagem `:stable` trocaria de versão
# sozinha (e a do cirruslabs parou de publicar versões novas).
FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0 AS web

RUN apt-get update \
    && apt-get install -y --no-install-recommends git curl unzip xz-utils ca-certificates \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /web
COPY frontend/pubspec.yaml frontend/pubspec.lock ./
RUN version="$(sed -n 's/^  flutter: *\([0-9][0-9.]*\) *$/\1/p' pubspec.yaml)" \
    && test -n "$version" \
    && git clone --depth 1 --branch "$version" https://github.com/flutter/flutter.git /opt/flutter
ENV PATH="/opt/flutter/bin:${PATH}"
RUN flutter config --no-analytics --no-cli-animations \
    && flutter precache --web --no-android --no-ios \
    && flutter pub get

COPY frontend/ ./
# `--no-web-resources-cdn` empacota CanvasKit/WASM localmente para funcionar
# em LAN/VPN offline e respeitar a CSP restritiva de `backend/src/spa.rs`.
# A versão entra no app para ele saber, ao reconectar, que a central mudou
# (`core/update/web_update_provider.dart`). Mesmo formato do `build.rs` da
# central: `v1.2.3 (abc1234)`. Sem ela (build local), vale a primeira que a
# central informar.
ARG BUILD_VERSION=
ARG BUILD_SHA=
RUN app_build="${BUILD_VERSION:+$BUILD_VERSION ($(printf '%.7s' "${BUILD_SHA:-dev}"))}" \
    && flutter build web --release --no-web-resources-cdn \
         --dart-define="APP_BUILD_VERSION=$app_build" \
    && mv build/web dist

# `-k` mantém o original: o `ServeDir` só entrega o `.gz` a quem anunciar
# `Accept-Encoding: gzip`, e ainda precisa do arquivo cru para os demais.
# `-9` porque isto roda uma vez por build, não uma vez por request.
RUN find dist -type f \
      \( -name '*.js' -o -name '*.css' -o -name '*.html' \
         -o -name '*.svg' -o -name '*.json' -o -name '*.webmanifest' \
         -o -name '*.wasm' -o -name '*.ttf' -o -name '*.otf' \) \
      -size +1k -exec gzip -9 -k {} \;

# ------------------------------------------------------------- rust-base ----
# Fonte e toolchain, sem compilar nada: `builder` (a central) e
# `agent-builder` (o agente) partem daqui, e cada `--target` compila só o seu.
FROM rust:slim-trixie@sha256:391b75c3f92c9be38199a8c5b93a4e05394f1b33e288aac99f327706f918a578 AS rust-base

WORKDIR /usr/src/app

# Compilações em paralelo. Sem limite o cargo usa todos os núcleos, e no crate
# `backend` (grande) cada um vira um fio de otimização do LLVM com a sua
# memória: num Docker Desktop de 8 GB dividido com outros containers o build
# morre com "cannot allocate memory". 4 cabe com folga; com pouca memória livre,
# `CARGO_BUILD_JOBS=2` no `.env` (o compose repassa).
ARG CARGO_BUILD_JOBS=4
ENV CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS}

# `pkg-config`/`libssl-dev` para as crates que compilam contra o sistema;
# `ca-certificates` para o DoH do checker de DNS funcionar já no build de teste.
RUN apt-get update \
    && apt-get install -y --no-install-recommends pkg-config libssl-dev ca-certificates \
    && rm -rf /var/lib/apt/lists/*

# A versão do Rust é a de `rust-toolchain.toml` (a mesma do CI e do ambiente
# local), não a da imagem base; instalada numa camada própria, fica em cache.
COPY backend/rust-toolchain.toml .
RUN rustup toolchain install && rustc --version

COPY backend/ .

# `LOCO_ENV=production` exige este arquivo no runtime. Falhar no build deixa o
# problema explícito antes que uma imagem incompleta chegue ao servidor.
RUN test -f config/production.yaml

# Identidade de build da central e do agente (ADR 033): ambos os estágios
# (`builder` e `agent-builder`) partem daqui e leem via `option_env!`.
ARG BUILD_VERSION=
ARG BUILD_SHA=
ENV BUILD_VERSION=${BUILD_VERSION} \
    BUILD_SHA=${BUILD_SHA}

# --------------------------------------------------------------- builder ----
FROM rust-base AS builder

# Os dois `cache` mounts são o que separa "recompilar o projeto" de "recompilar
# 400 crates de terceiros". Sem eles, qualquer alteração de fonte invalida o
# `COPY` e o build recomeça do zero — cinco minutos por vez.
#
# O `target/` fica **dentro** do cache mount, que não existe na camada final.
# Por isso o binário é copiado para fora ainda dentro deste mesmo `RUN`: depois
# que ele termina, o diretório some.
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/src/app/target,sharing=locked \
    cargo build --release --bin backend-cli \
    && cp target/release/backend-cli /usr/local/bin/backend-cli

# ---------------------------------------------------------- agent-builder ----
# Agente dos servidores remotos (ADR 011) como binário **estático** (musl): o
# mesmo arquivo roda em qualquer distribuição, inclusive as de glibc antiga, e
# é o que a central serve em `/api/agents/download/<arch>`. Não há OpenSSL na
# árvore — TLS é rustls sobre ring e o SQLite é compilado junto —, então basta
# o `musl-gcc`.
FROM rust-base AS agent-builder
RUN apt-get update \
    && apt-get install -y --no-install-recommends musl-tools \
    && rm -rf /var/lib/apt/lists/* \
    && rustup target add "$(uname -m)-unknown-linux-musl"
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/src/app/target,sharing=locked \
    TARGET="$(uname -m)-unknown-linux-musl" \
    && cargo build --release --bin netmonitor-agent --target "$TARGET" \
    && cp "target/$TARGET/release/netmonitor-agent" /usr/local/bin/netmonitor-agent

# ------------------------------------------------------------------ agent ----
# Imagem do agente para quem prefere container ao systemd. Parte da imagem
# oficial do CLI do Docker porque o agente executa `docker compose` no host
# (a central nunca executa — AGENTS §7). Roda como root dentro do container:
# o socket da Engine já é equivalente a root no host, e o GID do grupo docker
# muda de servidor para servidor. O `git` é do deploy contínuo (ADR 021): o
# agente sincroniza o repositório da stack no commit da imagem.
FROM docker:28-cli@sha256:625d9431a9f54c5a2bc90f24f0e1c3d55b1349fd857dd85035f98c2c9acbdd4d AS agent
RUN apk add --no-cache tini ca-certificates git
COPY --from=agent-builder /usr/local/bin/netmonitor-agent /usr/local/bin/netmonitor-agent
# O registro do builder dedicado do buildx (ADR 023) mora no volume do
# agente: recriar o container não esquece o builder nem o cache dele.
ENV AGENT_STATE_DIR=/var/lib/netmonitor-agent \
    BUILDX_CONFIG=/var/lib/netmonitor-agent/buildx \
    AGENT_STACKS_DIR=/stacks \
    HOST_PROC=/host/proc \
    HOST_ROOT=/host
VOLUME ["/var/lib/netmonitor-agent"]
ENTRYPOINT ["/sbin/tini", "--", "/usr/local/bin/netmonitor-agent"]

# ----------------------------------------------------------------- spike ----
# Estágio usado só por `backend/docker-compose.icmp-spike.yml`. Compila os
# protótipos da Fase 0 para poderem ser executados dentro do mesmo ambiente da
# imagem final — que é justamente o que SPIKE-03 precisa responder.
FROM builder AS spike-builder
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/src/app/target,sharing=locked \
    cargo build --release --examples \
    && cp target/release/examples/spike_icmp_dgram \
          target/release/examples/spike_dns_wire \
          target/release/examples/spike_async_snmp \
          /usr/local/bin/

FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0 AS spike

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates iputils-ping \
    && rm -rf /var/lib/apt/lists/*

# Usuário sem privilégio: se o ICMP DGRAM funcionar aqui, funciona em produção.
RUN useradd --create-home --shell /usr/sbin/nologin app
COPY --from=spike-builder /usr/local/bin/spike_icmp_dgram /usr/local/bin/
COPY --from=spike-builder /usr/local/bin/spike_dns_wire /usr/local/bin/
COPY --from=spike-builder /usr/local/bin/spike_async_snmp /usr/local/bin/
USER app
CMD ["spike_icmp_dgram", "1.1.1.1"]

# ----------------------------------------------------------- rsync-rootfs ----
# O auxiliar do rsync das migrações entre servidores (ADR 026): o sistema de
# arquivos de um Alpine com rsync, um por arquitetura, que a central entrega
# a cada host como a imagem `netmonitor-rsync` da arquitetura dele (pelo
# canal do agente — o host não precisa de internet). O `apk --root --arch`
# instala sem executar nada (`--no-scripts`): dá para montar o arm64 numa
# máquina amd64. Os links que o script do busybox criaria (`sh`, `dd`) são os
# únicos que o auxiliar usa. Cada par é `<arquitetura no Alpine>:<nome que a
# Engine informa>` (`uname -m`), e o tar leva o segundo: é por ele que a
# central escolhe o arquivo do host.
FROM alpine:3.24@sha256:f59abe656b692d901e184be3445e084786602108599d2a51d229c0f5a48c71bf AS rsync-rootfs
RUN set -e; mkdir -p /rsync; \
    for pair in x86_64:x86_64 aarch64:aarch64 armv7:armv7l armhf:armv6l \
                ppc64le:ppc64le s390x:s390x riscv64:riscv64; do \
      arch="${pair%%:*}"; engine="${pair##*:}"; \
      root="/tmp/root-$arch"; \
      mkdir -p "$root/etc/apk/keys" "$root/tmp"; \
      cp "/usr/share/apk/keys/$arch/"*.pub "$root/etc/apk/keys/"; \
      cp /etc/apk/repositories "$root/etc/apk/"; \
      apk add --quiet --root "$root" --arch "$arch" --initdb --update-cache \
        --no-scripts busybox musl rsync; \
      rm -rf "$root/var/cache/apk/"*; \
      ln -sf /bin/busybox "$root/bin/sh"; \
      ln -sf /bin/busybox "$root/bin/dd"; \
      chmod 1777 "$root/tmp"; \
      tar -C "$root" -cf "/rsync/$engine.tar" .; \
      rm -rf "$root"; \
    done

# --------------------------------------------------------------- runtime ----
FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0 AS runtime

# `wireguard-tools` traz `wg` e `wg-quick`; `iproute2` e `iptables` são o que o
# `wg-quick` chama para criar a interface e aplicar as regras de `PostUp`.
# Quando o kernel do host traz o WireGuard nativo (Linux ≥ 5.6), ele é usado
# direto; quando não traz (Synology DSM, QNAP, LXC), o `wg-quick` cai sozinho
# para o `wireguard-go` em userspace via `/dev/net/tun`.
# `tini` mantém o init mínimo para repassar sinais e fazer o entrypoint
# supervisionar tanto o watcher quanto a aplicação.
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
       ca-certificates curl wireguard-tools wireguard-go iproute2 iptables tini tzdata \
    && rm -rf /var/lib/apt/lists/*

RUN useradd --create-home --shell /usr/sbin/nologin app
WORKDIR /app

COPY --from=builder /usr/local/bin/backend-cli /usr/local/bin/backend-cli
# A central serve o binário do agente da própria arquitetura para o
# `install.sh` (ADR 011). Outras arquiteturas: publique o binário em
# `AGENT_DIST_DIR` com o nome `netmonitor-agent-<arch>`.
COPY --from=agent-builder /usr/local/bin/netmonitor-agent /app/agent-dist/netmonitor-agent
RUN mv /app/agent-dist/netmonitor-agent "/app/agent-dist/netmonitor-agent-$(uname -m)"
# Binários adicionais pré-compilados no CI (ex.: `netmonitor-agent-windows-x86_64.exe`,
# ADR 034). Em builds locais a pasta opcional não existe e o passo segue sem erro.
RUN --mount=type=bind,source=docker,target=/mnt/docker \
    for bin in /mnt/docker/agent-dist/netmonitor-agent-*; do \
      [ -f "$bin" ] && cp "$bin" /app/agent-dist/; \
    done; true
COPY --from=builder /usr/src/app/config /app/config
COPY --from=web /web/dist /app/web
COPY --from=rsync-rootfs /rsync /app/rsync
COPY docker/entrypoint.sh docker/wireguard-watcher.sh docker/healthcheck.sh docker/ping-group-range.sh \
     docker/init-secrets.sh /usr/local/bin/
RUN chmod +x /usr/local/bin/entrypoint.sh /usr/local/bin/wireguard-watcher.sh /usr/local/bin/healthcheck.sh \
    /usr/local/bin/ping-group-range.sh /usr/local/bin/init-secrets.sh

# Diretórios imutáveis por backend (`nft` / `legacy`) fora de `/run`: o watcher
# escolhe uma vez no boot e põe o diretório certo na frente do `PATH`, sem
# wrapper global nem escrita no tmpfs compartilhado com o usuário `app` (§7).
RUN for mode in nft legacy; do \
        dir="/usr/lib/netmonitor/iptables-${mode}"; \
        mkdir -p "${dir}"; \
        for p in iptables ip6tables; do \
            ln -s "/usr/sbin/${p}-${mode}" "${dir}/${p}"; \
            ln -s "/usr/sbin/${p}-${mode}-save" "${dir}/${p}-save"; \
            ln -s "/usr/sbin/${p}-${mode}-restore" "${dir}/${p}-restore"; \
        done; \
    done

# Configuração do túnel e os armazenamentos locais (o banco é o PostgreSQL do
# serviço `postgres`, ADR 020). O entrypoint acerta o dono antes de largar o
# privilégio: volume nomeado nasce do root.
RUN mkdir -p /data/wg && chown -R app:app /data
ENV LOCO_ENV=production \
    WEB_ROOT=/app/web \
    AGENT_DIST_DIR=/app/agent-dist \
    WG_CONFIG_DIR=/data/wg \
    TZ=America/Fortaleza

EXPOSE 3333
EXPOSE 51820/udp

# A API respondendo e o watcher do WireGuard vivo (`docker/healthcheck.sh`). O
# banco fica de fora: a queda dele é passageira e reiniciar a central não a
# resolve.
HEALTHCHECK --interval=30s --timeout=5s --start-period=15s --retries=3 \
    CMD ["/usr/local/bin/healthcheck.sh"]

ENTRYPOINT ["/usr/bin/tini", "-g", "--"]
CMD ["/usr/local/bin/entrypoint.sh", "backend-cli", "start"]
