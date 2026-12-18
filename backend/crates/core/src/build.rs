//! Metadados de compilação da central (versão do pacote + commit).

/// A versão que a central declara (`Hooks::app_version`), usada nos backups e
/// no diagnóstico operacional: versão do pacote mais commit do build, quando
/// houver.
#[must_use]
pub fn app_version() -> String {
    format!(
        "{} ({})",
        env!("CARGO_PKG_VERSION"),
        option_env!("BUILD_SHA")
            .or(option_env!("GITHUB_SHA"))
            .unwrap_or("dev")
    )
}
