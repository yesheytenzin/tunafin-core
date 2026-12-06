use super::*;
use anyhow::Context;
use rusqlite::{params_from_iter, types::Value as SqlValue, OpenFlags};
use std::path::{Path, PathBuf};

const TABLES: &[&str] = &["chat", "turn", "message", "session", "event", "delegation", "attachment", "agent_setting"];

impl Store {
    pub fn import_from(&self, path: &Path, chats_dir: &Path) -> Result<(bool, usize)> {
        let count: i64 = self.conn.query_row("SELECT COUNT(*) FROM chat", [], |row| row.get(0))?;
        if count > 0 {
            return Ok((false, 0));
        }
        let source = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        for table in TABLES {
            let exists: bool = source.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
                [table],
                |row| row.get(0),
            )?;
            if !exists {
                bail!("{} is not a chats database: no {table} table", path.display());
            }
        }
        let tx = self.conn.unchecked_transaction()?;
        tx.execute_batch("PRAGMA defer_foreign_keys = ON")?;
        let mut chats = 0;
        for table in TABLES {
            let copied = copy_table(&tx, &source, table).with_context(|| format!("copying {table}"))?;
            if *table == "chat" {
                chats = copied;
            }
        }
        tx.commit().with_context(|| "committing the import")?;
        self.copy_attachments(chats_dir)?;
        Ok((true, chats))
    }

    fn copy_attachments(&self, chats_dir: &Path) -> Result<()> {
        let rows: Vec<(String, String, String)> = {
            let mut stmt = self.conn.prepare("SELECT id, chat, path FROM attachment")?;
            stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect::<rusqlite::Result<_>>()?
        };
        for (id, chat, path) in rows {
            let file = Path::new(&path);
            if !file.is_file() {
                continue;
            }
            let dir = chats_dir.join(&chat);
            std::fs::create_dir_all(&dir)?;
            let dest = available(&dir, file);
            std::fs::copy(file, &dest)?;
            self.conn
                .execute("UPDATE attachment SET path = ?2 WHERE id = ?1", params![id, dest.to_string_lossy()])?;
        }
        Ok(())
    }
}

fn copy_table(target: &Connection, source: &Connection, table: &str) -> Result<usize> {
    let columns: Vec<String> = {
        let mut stmt = source.prepare(&format!("PRAGMA table_info({table})"))?;
        stmt.query_map([], |row| row.get(1))?.collect::<rusqlite::Result<_>>()?
    };
    if columns.is_empty() {
        bail!("{table}: no columns");
    }
    let list = columns.join(", ");
    let placeholders: Vec<String> = (1..=columns.len()).map(|index| format!("?{index}")).collect();
    let insert = format!("INSERT INTO {table} ({list}) VALUES ({})", placeholders.join(", "));
    let mut stmt = source.prepare(&format!("SELECT {list} FROM {table}"))?;
    let mut rows = stmt.query([])?;
    let mut copied = 0;
    while let Some(row) = rows.next()? {
        let values: Vec<SqlValue> =
            (0..columns.len()).map(|index| row.get::<_, SqlValue>(index)).collect::<rusqlite::Result<_>>()?;
        target.execute(&insert, params_from_iter(values))?;
        copied += 1;
    }
    Ok(copied)
}

fn available(dir: &Path, file: &Path) -> PathBuf {
    let name = file.file_name().map_or_else(|| "attachment".into(), |name| name.to_os_string());
    let candidate = dir.join(&name);
    if !candidate.exists() {
        return candidate;
    }
    let name = Path::new(&name);
    let stem = name.file_stem().map_or_else(|| "attachment".into(), |stem| stem.to_os_string());
    let extension = name.extension().map(|extension| format!(".{}", extension.to_string_lossy()));
    for suffix in 2.. {
        let candidate = dir.join(format!("{}-{suffix}{}", stem.to_string_lossy(), extension.as_deref().unwrap_or("")));
        if !candidate.exists() {
            return candidate;
        }
    }
    unreachable!()
}
