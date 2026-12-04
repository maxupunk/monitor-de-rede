/// Política de nova tentativa dos providers: nenhuma.
///
/// O Riverpod 3 repete sozinho, com espera crescente, todo provider que falha.
/// Aqui isso viraria um ciclo automático de requisições (uma análise de log
/// pela IA refeita dez vezes, por exemplo), o que o projeto proíbe: o erro
/// aparece na tela e quem tenta de novo é o usuário. Vale para o app inteiro
/// pelo `ProviderScope` da raiz e, nos providers que fazem requisição, também
/// no próprio provider — assim nenhum escopo (o de um teste, por exemplo) a
/// perde.
Duration? noProviderRetry(int retryCount, Object error) => null;
