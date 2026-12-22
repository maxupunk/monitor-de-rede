//! Dono e permissões de um banco que vai ser **substituído**.
//!
//! O dump não leva nem um nem outro: num servidor novo os papéis não existem.
//! Mas substituir apaga os esquemas do próprio banco, e com eles os `GRANT` —
//! a aplicação que conecta com outro papel perderia o acesso, e até o `USAGE`
//! de todos em `public` sumiria. Por isso o que havia é anotado antes de
//! apagar e devolvido ao objeto de mesmo nome que a cópia recriou.

use sqlx::PgConnection;

use super::{exec, get, not_from_extension, rows, USER_NAMESPACES};
use crate::databases::{sql::quote_literal, DatabaseError};

/// Quantos avisos citam o objeto; o resto só entra na contagem.
const NAMED_WARNINGS: usize = 5;

/// Um `ALTER … OWNER` ou `GRANT` a refazer, se o objeto voltar.
pub(super) struct AccessRule {
    /// `to_reg*` que acha o objeto pelo nome.
    lookup: String,
    object: String,
    sql: String,
}

/// Anota dono e permissões do que [`super::restore_into`] vai apagar.
pub(super) async fn capture(conn: &mut PgConnection) -> Result<Vec<AccessRule>, DatabaseError> {
    // Com o caminho vazio, todo nome sai com o esquema.
    exec(conn, "SET LOCAL search_path = ''").await?;
    let list = rows(conn, &access_query()).await?;
    exec(conn, "RESET search_path").await?;
    list.iter()
        .map(|row| {
            Ok(AccessRule {
                lookup: get(row, "lookup")?,
                object: get(row, "q")?,
                sql: get(row, "sql")?,
            })
        })
        .collect()
}

/// Refaz o que couber nos objetos que voltaram; o que o servidor recusar vira
/// aviso — perder um `GRANT` não justifica desfazer a restauração.
pub(super) async fn reapply(
    conn: &mut PgConnection,
    rules: &[AccessRule],
) -> Result<Vec<String>, DatabaseError> {
    let mut refused = Vec::new();
    for rule in rules {
        let found = rows(
            conn,
            &format!(
                "SELECT pg_catalog.{}({}) IS NOT NULL AS found",
                rule.lookup,
                quote_literal(super::FAMILY, &rule.object)
            ),
        )
        .await?;
        if !found.first().map_or(Ok(false), |row| get(row, "found"))? {
            continue;
        }
        exec(conn, "SAVEPOINT acesso").await?;
        if let Err(error) = exec(conn, &rule.sql).await {
            exec(conn, "ROLLBACK TO SAVEPOINT acesso").await?;
            refused.push(format!("{} ({error})", rule.object));
        }
        exec(conn, "RELEASE SAVEPOINT acesso").await?;
    }
    if refused.is_empty() {
        return Ok(Vec::new());
    }
    let more = refused.len().saturating_sub(NAMED_WARNINGS);
    refused.truncate(NAMED_WARNINGS);
    let more = if more > 0 {
        format!(" e mais {more}")
    } else {
        String::new()
    };
    Ok(vec![format!(
        "dono ou permissão não devolvidos em {}{more} — confira o acesso da aplicação",
        refused.join(", ")
    )])
}

fn access_query() -> String {
    let own = |catalog: &str, oid: &str| not_from_extension(catalog, oid);
    format!(
        "WITH obj AS (
           SELECT 1 AS ord, 'to_regnamespace' AS lookup, format('%I', n.nspname) AS q,
                  n.nspowner AS owner, n.nspacl AS acl, 'SCHEMA' AS alter_kw, 'SCHEMA' AS grant_kw
             FROM pg_namespace n WHERE {USER_NAMESPACES} AND {schema}
           UNION ALL
           SELECT 2, 'to_regtype', format('%I.%I', n.nspname, t.typname),
                  t.typowner, t.typacl, 'TYPE', 'TYPE'
             FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace
             LEFT JOIN pg_class tc ON tc.oid = t.typrelid
            WHERE {USER_NAMESPACES} AND {ty}
              AND (t.typtype IN ('e', 'd', 'r') OR (t.typtype = 'c' AND tc.relkind = 'c'))
           UNION ALL
           SELECT 3, 'to_regclass', format('%I.%I', n.nspname, c.relname), c.relowner, c.relacl,
                  -- A sequência de uma coluna acompanha o dono da tabela.
                  CASE WHEN EXISTS (SELECT 1 FROM pg_depend d
                         WHERE c.relkind = 'S' AND d.classid = 'pg_class'::regclass
                           AND d.objid = c.oid AND d.refclassid = 'pg_class'::regclass
                           AND d.deptype IN ('a', 'i')) THEN NULL ELSE 'TABLE' END,
                  CASE c.relkind WHEN 'S' THEN 'SEQUENCE' ELSE 'TABLE' END
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
            WHERE {USER_NAMESPACES} AND {class} AND c.relkind IN ('r', 'p', 'v', 'm', 'S')
           UNION ALL
           SELECT 4, 'to_regprocedure', p.oid::regprocedure::text, p.proowner, p.proacl,
                  'ROUTINE', 'ROUTINE'
             FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
            WHERE {USER_NAMESPACES} AND {proc}
              AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.classid = 'pg_proc'::regclass
                               AND d.objid = p.oid AND d.deptype = 'i')
         ), rule AS (
           SELECT ord, lookup, q, 0 AS step,
                  format('ALTER %s %s OWNER TO %I', alter_kw, q, pg_get_userbyid(owner)) AS sql
             FROM obj WHERE alter_kw IS NOT NULL AND pg_get_userbyid(owner) <> current_user
           UNION ALL
           SELECT ord, lookup, q, 1, format('REVOKE ALL ON %s %s FROM PUBLIC', grant_kw, q)
             FROM obj WHERE acl IS NOT NULL
           UNION ALL
           SELECT o.ord, o.lookup, o.q, 2,
                  format('GRANT %s ON %s %s TO %s%s', string_agg(a.privilege_type, ', '),
                         o.grant_kw, o.q, {grantee}, {option})
             FROM obj o, aclexplode(o.acl) a WHERE a.grantee <> o.owner
            GROUP BY o.ord, o.lookup, o.q, o.grant_kw, a.grantee, a.is_grantable
           UNION ALL
           SELECT 3, 'to_regclass', format('%I.%I', n.nspname, c.relname), 3,
                  format('GRANT %s ON TABLE %I.%I TO %s%s',
                         string_agg(format('%s (%I)', a.privilege_type, at.attname), ', '),
                         n.nspname, c.relname, {grantee}, {option})
             FROM pg_attribute at JOIN pg_class c ON c.oid = at.attrelid
             JOIN pg_namespace n ON n.oid = c.relnamespace, aclexplode(at.attacl) a
            WHERE {USER_NAMESPACES} AND {class} AND NOT at.attisdropped
              AND a.grantee <> c.relowner
            GROUP BY n.nspname, c.relname, a.grantee, a.is_grantable
           UNION ALL
           SELECT 5, 'to_regnamespace', format('%I', n.nspname), 4,
                  format('ALTER DEFAULT PRIVILEGES FOR ROLE %I IN SCHEMA %I GRANT %s ON %s TO %s%s',
                         pg_get_userbyid(da.defaclrole), n.nspname,
                         string_agg(a.privilege_type, ', '),
                         CASE da.defaclobjtype WHEN 'r' THEN 'TABLES' WHEN 'S' THEN 'SEQUENCES'
                              WHEN 'f' THEN 'FUNCTIONS' ELSE 'TYPES' END, {grantee}, {option})
             FROM pg_default_acl da JOIN pg_namespace n ON n.oid = da.defaclnamespace,
                  aclexplode(da.defaclacl) a
            WHERE {USER_NAMESPACES} AND {schema}
            GROUP BY da.defaclrole, n.nspname, da.defaclobjtype, a.grantee, a.is_grantable
         )
         SELECT lookup, q, sql FROM rule ORDER BY ord, q, step, sql",
        schema = own("pg_namespace", "n.oid"),
        ty = own("pg_type", "t.oid"),
        class = own("pg_class", "c.oid"),
        proc = own("pg_proc", "p.oid"),
        grantee = "CASE a.grantee WHEN 0 THEN 'PUBLIC' \
                   ELSE quote_ident(pg_get_userbyid(a.grantee)) END",
        option = "CASE WHEN a.is_grantable THEN ' WITH GRANT OPTION' ELSE '' END",
    )
}
