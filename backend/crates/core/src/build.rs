//! Metadados de compilação da central e do agente (versão de release + commit).

use std::cmp::Ordering;

/// Tag de release injetada no build (`BUILD_VERSION`, ex.: `v1.0.17`), se houver.
#[must_use]
pub fn release_tag() -> Option<&'static str> {
    option_env!("BUILD_VERSION")
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn short_sha() -> &'static str {
    let raw = option_env!("BUILD_SHA")
        .or(option_env!("GITHUB_SHA"))
        .map(str::trim)
        .filter(|value| !value.is_empty());
    match raw {
        Some(sha) => {
            let len = sha.len().min(7);
            sha.get(..len).unwrap_or(sha)
        }
        None => "dev",
    }
}

/// A versão que a central e o agente declaram: `{BUILD_VERSION ou CARGO_PKG_VERSION} ({sha curto ou dev})`.
#[must_use]
pub fn app_version() -> String {
    format!(
        "{} ({})",
        release_tag().unwrap_or(env!("CARGO_PKG_VERSION")),
        short_sha()
    )
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedRelease<'a> {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Option<&'a str>,
}

fn parse_release(raw: &str) -> Option<ParsedRelease<'_>> {
    let token = raw.split_whitespace().next()?;
    let trimmed = token
        .strip_prefix('v')
        .or_else(|| token.strip_prefix('V'))
        .unwrap_or(token);
    let (core, pre) = match trimmed.split_once('-') {
        Some((core, pre)) if !pre.is_empty() => (core, Some(pre)),
        Some(_) => return None,
        None => (trimmed, None),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(ParsedRelease {
        major,
        minor,
        patch,
        pre,
    })
}

fn compare_pre(a: &str, b: &str) -> Ordering {
    for (sa, sb) in a.split('.').zip(b.split('.')) {
        let ord = match (sa.parse::<u64>(), sb.parse::<u64>()) {
            (Ok(na), Ok(nb)) => na.cmp(&nb),
            _ => sa.cmp(sb),
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    a.split('.').count().cmp(&b.split('.').count())
}

/// Compara duas versões/tags semver (`vX.Y.Z`, com ou sem prefixo `v`, aceitando
/// strings no formato `v1.0.17 (abc1234)`). Retorna `None` se alguma não for semver.
#[must_use]
pub fn compare_release(a: &str, b: &str) -> Option<Ordering> {
    let pa = parse_release(a)?;
    let pb = parse_release(b)?;
    let core = (pa.major, pa.minor, pa.patch).cmp(&(pb.major, pb.minor, pb.patch));
    if core != Ordering::Equal {
        return Some(core);
    }
    Some(match (pa.pre, pb.pre) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(xa), Some(xb)) => compare_pre(xa, xb),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_version_contem_versao_e_sha_entre_parenteses() {
        let version = app_version();
        assert!(version.contains('(') && version.ends_with(')'), "{version}");
    }

    #[test]
    fn compare_release_compara_tags_semver_com_ou_sem_v_e_sha() {
        assert_eq!(compare_release("v1.0.16", "v1.0.17"), Some(Ordering::Less));
        assert_eq!(
            compare_release("v1.0.17 (a1b2c3d)", "1.0.17 (fffffff)"),
            Some(Ordering::Equal)
        );
        assert_eq!(
            compare_release("v1.1.0", "v1.0.99"),
            Some(Ordering::Greater)
        );
        assert_eq!(
            compare_release("v1.0.17-rc.1", "v1.0.17"),
            Some(Ordering::Less)
        );
        assert_eq!(
            compare_release("v1.0.17-rc.2", "v1.0.17-rc.10"),
            Some(Ordering::Less)
        );
        assert_eq!(compare_release("dev", "v1.0.17"), None);
        assert_eq!(compare_release("1.0", "1.0.0"), None);
    }
}
