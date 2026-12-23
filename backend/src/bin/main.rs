use backend::app::App;
use backend::migrator::Migrator;
use loco_rs::cli;

// O runtime é montado à mão para os segredos `<VAR>_FILE` entrarem no
// ambiente antes de existir qualquer thread (`secret_files`).
fn main() -> loco_rs::Result<()> {
    backend::secret_files::load();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let outcome = runtime.block_on(cli::main::<App, Migrator>());
    // Descartar o runtime esperaria, sem prazo, a tarefa bloqueante em
    // andamento (a cópia de um backup para o NAS, por exemplo).
    runtime.shutdown_timeout(std::time::Duration::from_secs(2));
    outcome
}
