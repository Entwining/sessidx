//! What a statement reads, as SQLite resolves it: through views, common table
//! expressions and subqueries, which its text does not show.

use crate::counting::RELATIONS;
use anyhow::Result;
use rusqlite::{
    Connection,
    hooks::{AuthAction, AuthContext, Authorization},
};
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex, PoisonError},
};

/// The documented relations `sql` reads, each with the columns it takes from
/// them: an empty column where it takes none, as `count(*)` does.
pub fn reads(db: &mut Connection, sql: &str) -> Result<BTreeSet<(String, String)>> {
    let seen = Arc::new(Mutex::new(BTreeSet::new()));
    let collect = Arc::clone(&seen);
    let relation = |name: &str| RELATIONS.contains(&name);
    db.authorizer(Some(move |context: AuthContext<'_>| {
        if let AuthAction::Read {
            table_name,
            column_name,
        } = context.action
        {
            let mut seen = collect.lock().unwrap_or_else(PoisonError::into_inner);
            // A relation is read when it is the table read, or the view that
            // reads on its behalf.
            if relation(table_name) {
                seen.insert((table_name.to_owned(), column_name.to_owned()));
            } else if let Some(view) = context.accessor.filter(|a| relation(a)) {
                seen.insert((view.to_owned(), String::new()));
            }
        }
        Authorization::Allow
    }))?;
    let prepared = db.prepare(sql).map(drop);
    db.authorizer(None::<fn(AuthContext<'_>) -> Authorization>)?;
    prepared?;
    let mut seen = seen.lock().unwrap_or_else(PoisonError::into_inner);
    Ok(std::mem::take(&mut *seen))
}
