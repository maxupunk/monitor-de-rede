# ADR 035 — Conexão por OAuth no servidor MCP: controlar pelo WhatsApp com o Meta Muse

## Status

**Aceito** (2026-12-29) e implementado na central. Estende o
[ADR 024](024-servidor-mcp-seguro.md): mesmas ferramentas, escopos, travas e
auditoria. Guia de uso em [mcp.md](../mcp.md), §9.

**Ainda não validado com o Muse real.** Os testes percorrem o fluxo do lado da
central; a conexão a partir do aplicativo da Meta depende de uma conta com o
Muse liberado e de a central estar num domínio público.

## Contexto

O operador quer consultar e operar o NetMonitor conversando pelo WhatsApp. O
Meta Muse atende no WhatsApp e aceita conectores personalizados que apontam
para um servidor MCP remoto. Ele chama a partir da nuvem da Meta, então precisa
de um endereço público com HTTPS.

O `/mcp` só autenticava por token colado (`Authorization: Bearer nmm_...`). Os
guias publicados sobre o Muse (de terceiros; a ajuda da Meta não detalha o
protocolo) descrevem login por **OAuth** e, em alguns casos, uma chave de API.

## Decisão

1. **OAuth 2.1 na frente do token que já existe.** O fluxo termina num
   `mcp_tokens` comum: aparece na mesma lista, com os mesmos escopos, validade,
   revogação e auditoria. Não há um segundo tipo de credencial. A chave de API
   continua valendo, para o agente que a pedir.
2. **Só o necessário da especificação do MCP:** descoberta (RFC 9728 e
   RFC 8414, apontada pelo `401` do `/mcp`), registro dinâmico (RFC 7591),
   código de autorização com PKCE `S256`, cliente público. Sem `client_secret`
   e sem *refresh token*: a validade é a que a pessoa escolheu, e ao vencer ela
   conecta de novo.
3. **Quem libera é a pessoa, com a sessão dela**, em `/mcp/authorize`. A tela
   mostra o destino do acesso (o host, que o agente não inventa, ao contrário
   do nome) e abre em **somente leitura**; agir é escolha explícita. Ninguém
   libera mais do que o próprio papel, conferido ao liberar e ao trocar o código.
4. **Nada no banco antes do token.** O registro é aberto a qualquer um; uma
   tabela dele cresceria à vontade de quem chama. O `client_id` e o código são o
   próprio conteúdo cifrado com a `ENCRYPTION_KEY`. O código vale 5 minutos e uma
   vez: ele já traz o segredo do token, e o índice único de
   `mcp_tokens.token_hash` recusa a segunda gravação — entre processos também.
5. **As travas de origem são as mesmas.** Com **Permitir conexões fora da rede
   interna/VPN** desligado, nem a descoberta responde a quem é de fora. O
   endereço de volta precisa ser HTTPS (ou HTTP em `localhost`) e idêntico ao
   registrado.

## Alternativas consideradas

| Alternativa | Por que não |
| :--- | :--- |
| Bot próprio na WhatsApp Business API | Exige conta comercial, número, webhook e um laço de IA na central para o que o Muse já faz. |
| Só a chave de API | Não atende o agente que só sabe OAuth, e faz a pessoa copiar um segredo para uma conversa. |
| Tabelas de clientes e códigos | Escrita anônima no banco e rotina de limpeza, sem ganho: o conteúdo cifrado se confere sozinho. |
| Tokens curtos com *refresh* | Outro ciclo de credencial para guardar e revogar. A revogação na tela já corta o acesso na hora. |

## Consequências

- Girar a `ENCRYPTION_KEY` invalida os registros de agentes; o token emitido
  continua valendo e, ao conectar de novo, o agente se registra outra vez.
- O que o Muse consulta passa pela Meta. O guia da tela diz isso.
- A confirmação de ações antes de executar é do Muse; a central não a garante.
  O que ela garante são os escopos, o papel ao vivo, a aprovação dos alvos de
  deploy e as exclusões do ADR 024.
