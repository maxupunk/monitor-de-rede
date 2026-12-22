//! Os objetos que cercam as tabelas: tipos, busca textual, agregados, regras,
//! políticas de linha, estatísticas e comentários.
//!
//! Nenhum deles guarda dado, mas uma tabela com coluna de tipo composto não
//! nasce sem o tipo, e um banco restaurado sem as políticas expõe linhas que a
//! origem escondia. Por isso entram no dump, e não na lista de avisos.

use super::{get, not_from_extension, ordered_by, rows, Dumper, FAMILY, USER_NAMESPACES};
use crate::databases::{sql::quote_literal, DatabaseError};

/// Um tipo a criar e os tipos de que ele depende.
struct TypeItem {
    oid: i64,
    sql: String,
    deps: Vec<i64>,
}

impl Dumper<'_> {
    pub(super) async fn collations(&mut self) -> Result<(), DatabaseError> {
        // `colliculocale` virou `colllocale` no 17, e não existia antes do 15.
        let locale = match self.version_num {
            170_000.. => "co.colllocale",
            150_000.. => "co.colliculocale",
            _ => "NULL::text",
        };
        let list = rows(
            self.conn,
            &format!(
                "SELECT format('%I.%I', n.nspname, co.collname) AS q, co.collprovider::text AS provider, \
                 co.collisdeterministic AS deterministic, co.collcollate::text AS lc_collate, \
                 co.collctype::text AS lc_ctype, {locale} AS locale \
                 FROM pg_collation co JOIN pg_namespace n ON n.oid = co.collnamespace \
                 WHERE {USER_NAMESPACES} AND {} ORDER BY co.oid",
                not_from_extension("pg_collation", "co.oid")
            ),
        )
        .await?;
        if list.is_empty() {
            return Ok(());
        }
        self.out.section("Ordenações").await?;
        for row in &list {
            let collate: Option<String> = get(row, "lc_collate")?;
            let ctype: Option<String> = get(row, "lc_ctype")?;
            let locale: Option<String> = get(row, "locale")?;
            let mut options = vec![format!(
                "PROVIDER = {}",
                match get::<String>(row, "provider")?.as_str() {
                    "i" => "icu",
                    "b" => "builtin",
                    _ => "libc",
                }
            )];
            match (locale.or_else(|| collate.clone()), collate, ctype) {
                (_, Some(collate), Some(ctype)) if collate != ctype => {
                    options.push(format!("LC_COLLATE = {}", quote_literal(FAMILY, &collate)));
                    options.push(format!("LC_CTYPE = {}", quote_literal(FAMILY, &ctype)));
                }
                (Some(locale), _, _) => {
                    options.push(format!("LOCALE = {}", quote_literal(FAMILY, &locale)));
                }
                _ => {}
            }
            if !get::<bool>(row, "deterministic")? {
                options.push("DETERMINISTIC = false".to_string());
            }
            self.out
                .statement(&format!(
                    "CREATE COLLATION {} ({})",
                    get::<String>(row, "q")?,
                    options.join(", ")
                ))
                .await?;
        }
        Ok(())
    }

    /// Enums, compostos, domínios e intervalos, na ordem das dependências.
    pub(super) async fn types(&mut self) -> Result<(), DatabaseError> {
        self.progress.stage("Tipos");
        let multirange = if self.version_num >= 140_000 {
            "(SELECT quote_ident(mt.typname) FROM pg_type mt WHERE mt.oid = r.rngmultitypid)"
        } else {
            "NULL::text"
        };
        let own = not_from_extension("pg_type", "t.oid");
        let list = rows(
            self.conn,
            &format!(
                "SELECT t.oid::bigint AS oid, format('%I.%I', n.nspname, t.typname) AS q, \
                 t.typtype::text AS kind, \
                 ARRAY(SELECT e.enumlabel::text FROM pg_enum e WHERE e.enumtypid = t.oid \
                   ORDER BY e.enumsortorder) AS labels, \
                 format_type(t.typbasetype, t.typtypmod) AS base, \
                 (SELECT format('%I.%I', cn.nspname, co.collname) FROM pg_collation co \
                   JOIN pg_namespace cn ON cn.oid = co.collnamespace \
                   JOIN pg_type bt ON bt.oid = t.typbasetype \
                   WHERE co.oid = t.typcollation AND t.typcollation <> bt.typcollation) AS collation, \
                 (SELECT string_agg(quote_ident(a.attname) || ' ' || format_type(a.atttypid, a.atttypmod) \
                   || coalesce((SELECT format(' COLLATE %I.%I', cn.nspname, co.collname) \
                     FROM pg_collation co JOIN pg_namespace cn ON cn.oid = co.collnamespace \
                     JOIN pg_type bt ON bt.oid = a.atttypid \
                     WHERE co.oid = a.attcollation AND a.attcollation <> bt.typcollation), ''), \
                   ', ' ORDER BY a.attnum) \
                   FROM pg_attribute a WHERE a.attrelid = t.typrelid AND t.typrelid <> 0 \
                   AND a.attnum > 0 AND NOT a.attisdropped) AS attributes, \
                 format_type(r.rngsubtype, NULL) AS subtype, \
                 (SELECT format('%I.%I', ocn.nspname, oc.opcname) FROM pg_opclass oc \
                   JOIN pg_namespace ocn ON ocn.oid = oc.opcnamespace \
                   WHERE oc.oid = r.rngsubopc AND NOT oc.opcdefault) AS opclass, \
                 (SELECT format('%I.%I', cn.nspname, co.collname) FROM pg_collation co \
                   JOIN pg_namespace cn ON cn.oid = co.collnamespace \
                   JOIN pg_type bt ON bt.oid = r.rngsubtype \
                   WHERE co.oid = r.rngcollation AND r.rngcollation <> bt.typcollation) AS range_collation, \
                 (SELECT format('%I.%I', dn.nspname, dp.proname) FROM pg_proc dp \
                   JOIN pg_namespace dn ON dn.oid = dp.pronamespace \
                   WHERE dp.oid = r.rngsubdiff AND dn.nspname = 'pg_catalog') AS subdiff, \
                 coalesce(r.rngcanonical::oid <> 0 OR (r.rngsubdiff::oid <> 0 AND NOT EXISTS \
                   (SELECT 1 FROM pg_proc dp WHERE dp.oid = r.rngsubdiff \
                    AND dp.pronamespace = 'pg_catalog'::regnamespace)), false) AS custom_range, \
                 {multirange} AS multirange, \
                 ARRAY(SELECT (CASE WHEN dt.typcategory = 'A' THEN dt.typelem ELSE dt.oid END)::bigint \
                   FROM pg_type dt WHERE dt.oid = t.typbasetype OR dt.oid = r.rngsubtype \
                   OR dt.oid IN (SELECT a.atttypid FROM pg_attribute a WHERE a.attrelid = t.typrelid \
                     AND t.typrelid <> 0 AND a.attnum > 0 AND NOT a.attisdropped)) AS deps \
                 FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace \
                 LEFT JOIN pg_range r ON r.rngtypid = t.oid \
                 WHERE (t.typtype IN ('e', 'd', 'r') OR (t.typtype = 'c' AND EXISTS \
                   (SELECT 1 FROM pg_class c WHERE c.oid = t.typrelid AND c.relkind = 'c'))) \
                 AND {USER_NAMESPACES} AND {own} ORDER BY t.oid"
            ),
        )
        .await?;
        if list.is_empty() {
            return Ok(());
        }
        let mut items = Vec::with_capacity(list.len());
        for row in &list {
            let name: String = get(row, "q")?;
            let sql = match get::<String>(row, "kind")?.as_str() {
                "e" => {
                    let labels: Vec<String> = get::<Vec<String>>(row, "labels")?
                        .iter()
                        .map(|label| quote_literal(FAMILY, label))
                        .collect();
                    format!("CREATE TYPE {name} AS ENUM ({})", labels.join(", "))
                }
                "d" => {
                    let mut sql =
                        format!("CREATE DOMAIN {name} AS {}", get::<String>(row, "base")?);
                    if let Some(collation) = get::<Option<String>>(row, "collation")? {
                        sql.push_str(&format!(" COLLATE {collation}"));
                    }
                    sql
                }
                "r" => {
                    if get::<bool>(row, "custom_range")? {
                        self.stats.warnings.push(format!(
                            "o tipo de intervalo {name} usa função própria (canonical ou \
                             subtype_diff), que não entra no backup"
                        ));
                    }
                    let mut options = vec![format!("SUBTYPE = {}", get::<String>(row, "subtype")?)];
                    for (column, option) in [
                        ("opclass", "SUBTYPE_OPCLASS"),
                        ("range_collation", "COLLATION"),
                        ("subdiff", "SUBTYPE_DIFF"),
                        ("multirange", "MULTIRANGE_TYPE_NAME"),
                    ] {
                        if let Some(value) = get::<Option<String>>(row, column)? {
                            options.push(format!("{option} = {value}"));
                        }
                    }
                    format!("CREATE TYPE {name} AS RANGE ({})", options.join(", "))
                }
                _ => format!(
                    "CREATE TYPE {name} AS ({})",
                    get::<Option<String>>(row, "attributes")?.unwrap_or_default()
                ),
            };
            items.push(TypeItem {
                oid: get(row, "oid")?,
                sql,
                deps: get(row, "deps")?,
            });
        }
        let items = ordered_by(items, |item| item.oid, |item| item.deps.clone());
        self.out.section("Tipos").await?;
        for item in items {
            self.out.statement(&item.sql).await?;
        }
        Ok(())
    }

    /// Default, `NOT NULL` e checks dos domínios. Depois das funções, que um
    /// check pode chamar; antes das tabelas, que já os usam.
    pub(super) async fn domain_rules(&mut self) -> Result<(), DatabaseError> {
        let list = rows(
            self.conn,
            &format!(
                "SELECT format('%I.%I', n.nspname, t.typname) AS q, t.typnotnull AS notnull, \
                 pg_get_expr(t.typdefaultbin, 'pg_catalog.pg_type'::regclass) AS def, \
                 ARRAY(SELECT quote_ident(c.conname) || ' ' || pg_get_constraintdef(c.oid) \
                   FROM pg_constraint c WHERE c.contypid = t.oid AND c.contype = 'c' \
                   ORDER BY c.conname) AS checks \
                 FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace \
                 WHERE t.typtype = 'd' AND {USER_NAMESPACES} AND {} ORDER BY t.oid",
                not_from_extension("pg_type", "t.oid")
            ),
        )
        .await?;
        for row in &list {
            let name: String = get(row, "q")?;
            if let Some(default) = get::<Option<String>>(row, "def")? {
                self.out
                    .statement(&format!("ALTER DOMAIN {name} SET DEFAULT {default}"))
                    .await?;
            }
            if get::<bool>(row, "notnull")? {
                self.out
                    .statement(&format!("ALTER DOMAIN {name} SET NOT NULL"))
                    .await?;
            }
            for check in get::<Vec<String>>(row, "checks")? {
                self.out
                    .statement(&format!("ALTER DOMAIN {name} ADD CONSTRAINT {check}"))
                    .await?;
            }
        }
        Ok(())
    }

    /// Dicionários e configurações de busca textual (índice ou coluna gerada
    /// com `to_tsvector('minha_config', …)` não nasce sem eles).
    pub(super) async fn text_search(&mut self) -> Result<(), DatabaseError> {
        let dictionaries = rows(
            self.conn,
            &format!(
                "SELECT format('%I.%I', n.nspname, d.dictname) AS q, \
                 format('%I.%I', tn.nspname, tt.tmplname) AS template, d.dictinitoption AS options \
                 FROM pg_ts_dict d JOIN pg_namespace n ON n.oid = d.dictnamespace \
                 JOIN pg_ts_template tt ON tt.oid = d.dicttemplate \
                 JOIN pg_namespace tn ON tn.oid = tt.tmplnamespace \
                 WHERE {USER_NAMESPACES} AND {} ORDER BY d.oid",
                not_from_extension("pg_ts_dict", "d.oid")
            ),
        )
        .await?;
        let configs = rows(
            self.conn,
            &format!(
                "SELECT format('%I.%I', n.nspname, c.cfgname) AS q, \
                 format('%I.%I', pn.nspname, p.prsname) AS parser, \
                 ARRAY(SELECT format('%I WITH %s', tk.alias, \
                     string_agg(format('%I.%I', dn.nspname, d.dictname), ', ' ORDER BY m.mapseqno)) \
                   FROM pg_ts_config_map m JOIN ts_token_type(c.cfgparser) tk ON tk.tokid = m.maptokentype \
                   JOIN pg_ts_dict d ON d.oid = m.mapdict JOIN pg_namespace dn ON dn.oid = d.dictnamespace \
                   WHERE m.mapcfg = c.oid GROUP BY tk.tokid, tk.alias ORDER BY tk.tokid) AS mappings \
                 FROM pg_ts_config c JOIN pg_namespace n ON n.oid = c.cfgnamespace \
                 JOIN pg_ts_parser p ON p.oid = c.cfgparser \
                 JOIN pg_namespace pn ON pn.oid = p.prsnamespace \
                 WHERE {USER_NAMESPACES} AND {} ORDER BY c.oid",
                not_from_extension("pg_ts_config", "c.oid")
            ),
        )
        .await?;
        if dictionaries.is_empty() && configs.is_empty() {
            return Ok(());
        }
        self.out.section("Busca textual").await?;
        for row in &dictionaries {
            let options = get::<Option<String>>(row, "options")?
                .map(|options| format!(", {options}"))
                .unwrap_or_default();
            self.out
                .statement(&format!(
                    "CREATE TEXT SEARCH DICTIONARY {} (TEMPLATE = {}{options})",
                    get::<String>(row, "q")?,
                    get::<String>(row, "template")?
                ))
                .await?;
        }
        for row in &configs {
            let name: String = get(row, "q")?;
            self.out
                .statement(&format!(
                    "CREATE TEXT SEARCH CONFIGURATION {name} (PARSER = {})",
                    get::<String>(row, "parser")?
                ))
                .await?;
            for mapping in get::<Vec<String>>(row, "mappings")? {
                self.out
                    .statement(&format!(
                        "ALTER TEXT SEARCH CONFIGURATION {name} ADD MAPPING FOR {mapping}"
                    ))
                    .await?;
            }
        }
        Ok(())
    }

    pub(super) async fn aggregates(&mut self) -> Result<(), DatabaseError> {
        let list = rows(
            self.conn,
            &format!(
                "SELECT format('%I.%I', n.nspname, p.proname) AS q, \
                 CASE WHEN p.pronargs = 0 THEN '*' ELSE pg_get_function_arguments(p.oid) END AS args, \
                 a.aggtransfn::regproc::text AS sfunc, format_type(a.aggtranstype, NULL) AS stype, \
                 a.aggtransspace AS sspace, \
                 CASE WHEN a.aggfinalfn::oid <> 0 THEN a.aggfinalfn::regproc::text END AS finalfunc, \
                 a.aggfinalextra AS finalextra, a.aggfinalmodify::text AS finalmodify, \
                 CASE WHEN a.aggcombinefn::oid <> 0 THEN a.aggcombinefn::regproc::text END AS combinefunc, \
                 CASE WHEN a.aggserialfn::oid <> 0 THEN a.aggserialfn::regproc::text END AS serialfunc, \
                 CASE WHEN a.aggdeserialfn::oid <> 0 THEN a.aggdeserialfn::regproc::text END AS deserialfunc, \
                 a.agginitval AS initcond, a.aggkind::text AS kind, p.proparallel::text AS parallel \
                 FROM pg_aggregate a JOIN pg_proc p ON p.oid = a.aggfnoid \
                 JOIN pg_namespace n ON n.oid = p.pronamespace \
                 WHERE {USER_NAMESPACES} AND {} ORDER BY p.oid",
                not_from_extension("pg_proc", "p.oid")
            ),
        )
        .await?;
        if list.is_empty() {
            return Ok(());
        }
        self.out.section("Agregados").await?;
        for row in &list {
            let mut options = vec![
                format!("SFUNC = {}", get::<String>(row, "sfunc")?),
                format!("STYPE = {}", get::<String>(row, "stype")?),
            ];
            let space: i32 = get(row, "sspace")?;
            if space > 0 {
                options.push(format!("SSPACE = {space}"));
            }
            if let Some(function) = get::<Option<String>>(row, "finalfunc")? {
                options.push(format!("FINALFUNC = {function}"));
                if get::<bool>(row, "finalextra")? {
                    options.push("FINALFUNC_EXTRA".to_string());
                }
                match get::<String>(row, "finalmodify")?.as_str() {
                    "s" => options.push("FINALFUNC_MODIFY = SHAREABLE".to_string()),
                    "w" => options.push("FINALFUNC_MODIFY = READ_WRITE".to_string()),
                    _ => options.push("FINALFUNC_MODIFY = READ_ONLY".to_string()),
                }
            }
            for (column, option) in [
                ("combinefunc", "COMBINEFUNC"),
                ("serialfunc", "SERIALFUNC"),
                ("deserialfunc", "DESERIALFUNC"),
            ] {
                if let Some(function) = get::<Option<String>>(row, column)? {
                    options.push(format!("{option} = {function}"));
                }
            }
            if let Some(initial) = get::<Option<String>>(row, "initcond")? {
                options.push(format!("INITCOND = {}", quote_literal(FAMILY, &initial)));
            }
            if get::<String>(row, "kind")? == "h" {
                options.push("HYPOTHETICAL".to_string());
            }
            match get::<String>(row, "parallel")?.as_str() {
                "s" => options.push("PARALLEL = SAFE".to_string()),
                "r" => options.push("PARALLEL = RESTRICTED".to_string()),
                _ => {}
            }
            self.out
                .statement(&format!(
                    "CREATE AGGREGATE {}({}) ({})",
                    get::<String>(row, "q")?,
                    get::<String>(row, "args")?,
                    options.join(", ")
                ))
                .await?;
        }
        Ok(())
    }

    pub(super) async fn statistics(&mut self) -> Result<(), DatabaseError> {
        let list = rows(
            self.conn,
            &format!(
                "SELECT pg_get_statisticsobjdef(s.oid) AS def FROM pg_statistic_ext s \
                 JOIN pg_class c ON c.oid = s.stxrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE {USER_NAMESPACES} AND {} ORDER BY s.oid",
                not_from_extension("pg_class", "c.oid")
            ),
        )
        .await?;
        if list.is_empty() {
            return Ok(());
        }
        self.out.section("Estatísticas").await?;
        for row in &list {
            self.out.statement(&get::<String>(row, "def")?).await?;
        }
        Ok(())
    }

    pub(super) async fn rules(&mut self) -> Result<(), DatabaseError> {
        let list = rows(
            self.conn,
            &format!(
                "SELECT pg_get_ruledef(r.oid) AS def, format('%I.%I', n.nspname, c.relname) AS tbl, \
                 quote_ident(r.rulename) AS q, r.ev_enabled::text AS enabled \
                 FROM pg_rewrite r JOIN pg_class c ON c.oid = r.ev_class \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE r.rulename <> '_RETURN' AND {USER_NAMESPACES} AND {} ORDER BY r.oid",
                not_from_extension("pg_class", "c.oid")
            ),
        )
        .await?;
        if list.is_empty() {
            return Ok(());
        }
        self.out.section("Regras").await?;
        for row in &list {
            self.out.statement(&get::<String>(row, "def")?).await?;
            self.firing_mode(
                "RULE",
                &get::<String>(row, "tbl")?,
                &get::<String>(row, "q")?,
                &get::<String>(row, "enabled")?,
            )
            .await?;
        }
        Ok(())
    }

    /// Trigger ou regra que não está no modo padrão: desligado na origem,
    /// desligado na cópia.
    pub(super) async fn firing_mode(
        &mut self,
        kind: &str,
        table: &str,
        name: &str,
        enabled: &str,
    ) -> Result<(), DatabaseError> {
        let mode = match enabled {
            "D" => "DISABLE",
            "R" => "ENABLE REPLICA",
            "A" => "ENABLE ALWAYS",
            _ => return Ok(()),
        };
        self.out
            .statement(&format!("ALTER TABLE {table} {mode} {kind} {name}"))
            .await
    }

    /// Segurança de linha. Por último: ligada antes, atrapalharia a carga.
    pub(super) async fn row_security(&mut self) -> Result<(), DatabaseError> {
        let tables = rows(
            self.conn,
            &format!(
                "SELECT format('%I.%I', n.nspname, c.relname) AS q, c.relforcerowsecurity AS forced, \
                 c.relrowsecurity AS enabled \
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE (c.relrowsecurity OR c.relforcerowsecurity) AND c.relkind IN ('r', 'p') \
                 AND {USER_NAMESPACES} AND {} ORDER BY c.oid",
                not_from_extension("pg_class", "c.oid")
            ),
        )
        .await?;
        let policies = rows(
            self.conn,
            &format!(
                "SELECT quote_ident(p.polname) AS q, format('%I.%I', n.nspname, c.relname) AS tbl, \
                 p.polpermissive AS permissive, p.polcmd::text AS cmd, \
                 pg_get_expr(p.polqual, p.polrelid) AS using_expr, \
                 pg_get_expr(p.polwithcheck, p.polrelid) AS check_expr, \
                 ARRAY(SELECT quote_ident(r.rolname) FROM pg_roles r WHERE r.oid = ANY(p.polroles) \
                   ORDER BY r.rolname) AS roles \
                 FROM pg_policy p JOIN pg_class c ON c.oid = p.polrelid \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE {USER_NAMESPACES} AND {} ORDER BY p.oid",
                not_from_extension("pg_class", "c.oid")
            ),
        )
        .await?;
        if tables.is_empty() && policies.is_empty() {
            return Ok(());
        }
        self.out.section("Segurança de linha").await?;
        let mut role_bound = 0_usize;
        for row in &policies {
            let roles: Vec<String> = get(row, "roles")?;
            let mut sql = format!(
                "CREATE POLICY {} ON {} AS {} FOR {} TO {}",
                get::<String>(row, "q")?,
                get::<String>(row, "tbl")?,
                if get::<bool>(row, "permissive")? {
                    "PERMISSIVE"
                } else {
                    "RESTRICTIVE"
                },
                match get::<String>(row, "cmd")?.as_str() {
                    "r" => "SELECT",
                    "a" => "INSERT",
                    "w" => "UPDATE",
                    "d" => "DELETE",
                    _ => "ALL",
                },
                if roles.is_empty() {
                    "PUBLIC".to_string()
                } else {
                    roles.join(", ")
                }
            );
            if let Some(expression) = get::<Option<String>>(row, "using_expr")? {
                sql.push_str(&format!(" USING ({expression})"));
            }
            if let Some(expression) = get::<Option<String>>(row, "check_expr")? {
                sql.push_str(&format!(" WITH CHECK ({expression})"));
            }
            if !roles.is_empty() {
                // Papel é do servidor, não do banco: sem ele no destino a
                // política não nasce, e a tabela segue fechada (RLS ligada),
                // em vez de derrubar a restauração inteira.
                role_bound += 1;
                sql = format!(
                    "DO $nm_politica$ BEGIN {sql}; EXCEPTION WHEN undefined_object THEN \
                     RAISE WARNING 'política não criada: %', SQLERRM; END $nm_politica$"
                );
            }
            self.out.statement(&sql).await?;
        }
        for row in &tables {
            let name: String = get(row, "q")?;
            for (column, clause) in [("enabled", "ENABLE"), ("forced", "FORCE")] {
                if get::<bool>(row, column)? {
                    self.out
                        .statement(&format!("ALTER TABLE {name} {clause} ROW LEVEL SECURITY"))
                        .await?;
                }
            }
        }
        if role_bound > 0 {
            self.stats.warnings.push(format!(
                "{role_bound} política(s) de linha citam papéis do servidor: crie os mesmos \
                 papéis no destino antes de restaurar"
            ));
        }
        Ok(())
    }

    pub(super) async fn comments(&mut self) -> Result<(), DatabaseError> {
        let list = rows(
            self.conn,
            &format!(
                "SELECT s.target, d.description FROM pg_description d JOIN ( \
                   SELECT 'pg_class'::regclass::oid AS classoid, c.oid AS objoid, 0 AS sub, \
                     CASE c.relkind WHEN 'v' THEN 'VIEW' WHEN 'm' THEN 'MATERIALIZED VIEW' \
                       WHEN 'S' THEN 'SEQUENCE' ELSE 'TABLE' END \
                     || format(' %I.%I', n.nspname, c.relname) AS target \
                   FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                   WHERE c.relkind IN ('r', 'p', 'v', 'm', 'S') AND {USER_NAMESPACES} AND {class} \
                   UNION ALL \
                   SELECT 'pg_class'::regclass::oid, c.oid, a.attnum, \
                     format('COLUMN %I.%I.%I', n.nspname, c.relname, a.attname) \
                   FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                   JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped \
                   WHERE c.relkind IN ('r', 'p', 'v', 'm', 'c') AND {USER_NAMESPACES} AND {class} \
                   UNION ALL \
                   SELECT 'pg_proc'::regclass::oid, p.oid, 0, \
                     CASE p.prokind WHEN 'p' THEN 'PROCEDURE ' ELSE 'FUNCTION ' END || p.oid::regprocedure::text \
                   FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
                   WHERE p.prokind IN ('f', 'p') AND {USER_NAMESPACES} AND {proc} \
                   UNION ALL \
                   SELECT 'pg_type'::regclass::oid, t.oid, 0, format('TYPE %I.%I', n.nspname, t.typname) \
                   FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace \
                   WHERE (t.typtype IN ('e', 'd', 'r') OR EXISTS (SELECT 1 FROM pg_class c \
                     WHERE c.oid = t.typrelid AND c.relkind = 'c')) AND {USER_NAMESPACES} AND {typ} \
                   UNION ALL \
                   SELECT 'pg_namespace'::regclass::oid, n.oid, 0, format('SCHEMA %I', n.nspname) \
                   FROM pg_namespace n WHERE {USER_NAMESPACES} AND n.nspname <> 'public' AND {nsp} \
                 ) s ON s.classoid = d.classoid AND s.objoid = d.objoid AND s.sub = d.objsubid \
                 ORDER BY d.classoid, d.objoid, d.objsubid",
                class = not_from_extension("pg_class", "c.oid"),
                proc = not_from_extension("pg_proc", "p.oid"),
                typ = not_from_extension("pg_type", "t.oid"),
                nsp = not_from_extension("pg_namespace", "n.oid"),
            ),
        )
        .await?;
        if list.is_empty() {
            return Ok(());
        }
        self.out.section("Comentários").await?;
        for row in &list {
            self.out
                .statement(&format!(
                    "COMMENT ON {} IS {}",
                    get::<String>(row, "target")?,
                    quote_literal(FAMILY, &get::<String>(row, "description")?)
                ))
                .await?;
        }
        Ok(())
    }
}

/// `reloptions` do catálogo (`{fillfactor=70}`) como cláusula `WITH (…)`.
pub(super) fn with_options(options: Option<Vec<String>>) -> String {
    let options: Vec<String> = options
        .unwrap_or_default()
        .iter()
        .filter_map(|option| option.split_once('='))
        .map(|(name, value)| format!("{name} = {}", quote_literal(FAMILY, value)))
        .collect();
    if options.is_empty() {
        String::new()
    } else {
        format!(" WITH ({})", options.join(", "))
    }
}
