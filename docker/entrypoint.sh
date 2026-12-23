#!/bin/sh
# ---------------------------------------------------------------------------
# NetMonitor · entrypoint do container único
#
# Roda como root só o que precisa de root, e larga o privilégio antes de chamar
# a aplicação:
#
#   1. acerta o dono de /data e do volume do token do agente local — volume
#      nomeado nasce do root — e prepara a pasta dos temporários;
#   2. sobe o watcher do WireGuard, se o container tiver NET_ADMIN, e o
#      reinicia automaticamente se ele morrer;
#   3. `exec` na aplicação como `app`, com todas as capabilities removidas.
#
# O passo 3 é o que mantém a fronteira do §7 do AGENTS.md: o processo da API
# continua sem NET_ADMIN e sem executar `wg`. Quem aplica a configuração é o
# watcher, e o canal entre os dois é arquivo — `wg0.conf` de ida, `wg0.status`
# de volta —, exatamente como era quando o WireGuard morava em outro container.
#
# `tini -g` é o PID 1 e repassa SIGTERM para todo o grupo de processos. O trap
# dentro de `start_watcher` encerra o watcher junto com a aplicação sem
# registrar reinício espúrio, evitando processos órfãos.
# ---------------------------------------------------------------------------
set -eu

DATA_DIR="${DATA_DIR:-/data}"
WG_CONFIG_DIR="${WG_CONFIG_DIR:-/data/wg}"
APP_USER="${APP_USER:-app}"

log() {
  echo "[netmonitor] $*"
}

# --- 1. diretórios de escrita -----------------------------------------------
mkdir -p "${DATA_DIR}" "${WG_CONFIG_DIR}"
# Só o que está com o dono errado, e sem descer em outro sistema de arquivos: um
# disco do host montado em /data/storage tem a pasta de montagem acertada, e os
# arquivos que já estavam lá continuam de quem são. `chown -R` tomava todos.
#
# Bind mount de host pode recusar o chown (Windows/WSL, NFS). Não é fatal: se o
# dono já estiver certo, a aplicação escreve do mesmo jeito — e se não estiver,
# o erro aparece na primeira escrita, com contexto melhor do que aqui.
find "${DATA_DIR}" "${WG_CONFIG_DIR}" -xdev \
  \( ! -user "${APP_USER}" -o ! -group "${APP_USER}" \) \
  -exec chown -h "${APP_USER}:${APP_USER}" {} + 2>/dev/null \
  || log "aviso: não foi possível ajustar o dono de ${DATA_DIR}/${WG_CONFIG_DIR}"

# O dump de um banco passa inteiro pela pasta temporária antes de ir ao destino,
# e o /tmp do compose é um tmpfs de 100 MB: um banco maior nunca teria backup. A
# pasta nasce vazia a cada boot do servidor — o que sobrou de um processo morto
# leva dados do banco e não serve para mais ninguém. Uma tarefa avulsa
# (`docker compose run`) não a esvazia: pode haver um backup em andamento.
if [ -z "${TMPDIR:-}" ]; then
  TMPDIR="${DATA_DIR}/.netmonitor-tmp"
  if [ "${1:-} ${2:-}" = "backend-cli start" ]; then
    rm -rf "${TMPDIR}" 2>/dev/null || true
  fi
  if ! { mkdir -p "${TMPDIR}" && chmod 0700 "${TMPDIR}" \
         && chown "${APP_USER}:${APP_USER}" "${TMPDIR}"; } 2>/dev/null; then
    log "aviso: não foi possível preparar ${TMPDIR}; temporários em /tmp"
    TMPDIR=/tmp
  fi
fi

# A API não monta o socket da Docker Engine (ADR 014): quem monta é o agente
# local, em outro container. Daqui ela só grava o token dele, num volume que os
# dois compartilham — e que nasce do root.
if [ -n "${LOCAL_AGENT_TOKEN_FILE:-}" ]; then
  agent_dir=$(dirname "${LOCAL_AGENT_TOKEN_FILE}")
  mkdir -p "${agent_dir}"
  chown "${APP_USER}:${APP_USER}" "${agent_dir}" 2>/dev/null \
    || log "aviso: não foi possível ajustar o dono de ${agent_dir}"
fi
APP_GROUPS=$(id -G "${APP_USER}" | tr ' ' ',')

# --- 2. watcher do WireGuard ------------------------------------------------
# CAP_NET_ADMIN é o bit 12 do CapEff. Sem ele o `wg-quick` não cria interface
# nenhuma, e subir o watcher só encheria o log de falha a cada 5 s — é o caso
# de quem sobe este mesmo container como probe remoto, sem VPN.
has_net_admin() {
  caps=$(awk '/^CapEff:/ { print $2 }' /proc/self/status 2>/dev/null || echo 0)
  [ $(( 0x${caps} & 0x1000 )) -ne 0 ]
}

WATCHER_PID=""

start_watcher() {
  trap 'if [ -n "${WATCHER_PID}" ]; then kill -TERM "${WATCHER_PID}" 2>/dev/null || true; wait "${WATCHER_PID}" 2>/dev/null || true; fi; exit 0' TERM INT
  while true; do
    log "iniciando watcher do WireGuard (${WG_CONFIG_DIR})"
    WG_CONFIG_DIR="${WG_CONFIG_DIR}" /usr/local/bin/wireguard-watcher.sh &
    WATCHER_PID=$!
    wait "${WATCHER_PID}" 2>/dev/null || true
    WATCHER_PID=""
    log "watcher do WireGuard saiu — reiniciando em 2s"
    sleep 2 &
    wait $! 2>/dev/null || true
  done
}

case "${WG_ENABLED:-auto}" in
  false | 0 | no | off)
    log "WireGuard desligado por WG_ENABLED"
    ;;
  *)
    if has_net_admin; then
      start_watcher &
    else
      log "sem CAP_NET_ADMIN — watcher do WireGuard não iniciado"
    fi
    ;;
esac

# --- 2.1. socket ICMP sem privilégio (ADR 003) ------------------------------
# Confere o sysctl e, se der, o libera como root antes de largar os privilégios.
# Quando não dá, o aviso sai no log com o comando para o host — antes era
# silêncio, e o primeiro sinal era o "ping indisponível" na tela.
/usr/local/bin/ping-group-range.sh "$(id -g "${APP_USER}")"

# --- 3. aplicação, sem privilégio -------------------------------------------
# `--inh-caps=-all` esvazia o conjunto herdável: nem por engano a aplicação
# recebe o NET_ADMIN que o watcher usa.
log "iniciando ${1:-backend-cli} como ${APP_USER}"
export TMPDIR
exec setpriv --reuid="${APP_USER}" --regid="${APP_USER}" --groups="${APP_GROUPS}" \
             --inh-caps=-all -- "$@"
