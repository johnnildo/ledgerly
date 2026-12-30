//! SQLite storage.
//!
//! Categories live in their own table; transactions point at them by id, so renaming a category
//! is one row and never touches history. The old name is kept as an alias, so a later import
//! that still says "Insurance:Life Insurance" lands in the renamed category. Names are unique
//! ignoring case: "Bills:Life insurance" and "Bills:Life Insurance" are one category.
//! Accounts work the same way: their own table, referenced by id, names unique ignoring case.
//!
//! Schema changes are numbered migrations, tracked in `PRAGMA user_version`.

use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;

/// Version 1: categories and their aliases, transactions with the account as text.
const SCHEMA_V1: &str = "
CREATE TABLE categories (
    id       INTEGER PRIMARY KEY,
    name     TEXT NOT NULL UNIQUE COLLATE NOCASE,
    archived INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE category_aliases (
    name        TEXT PRIMARY KEY COLLATE NOCASE,
    category_id INTEGER NOT NULL REFERENCES categories(id) ON DELETE CASCADE
);
CREATE TABLE transactions (
    id           TEXT PRIMARY KEY,
    source       TEXT NOT NULL,
    account      TEXT NOT NULL,
    date         TEXT NOT NULL,
    payee        TEXT NOT NULL,
    category_id  INTEGER REFERENCES categories(id),
    memo         TEXT NOT NULL,
    amount_cents INTEGER NOT NULL
);
CREATE INDEX transactions_date ON transactions(date);
CREATE INDEX transactions_category ON transactions(category_id);
";

/// `MIGRATIONS[i]` takes the database from version `i + 1` to `i + 2`. Each runs in one
/// transaction together with its `user_version` bump. Never edit one that has shipped; add
/// a new one.
const MIGRATIONS: &[&str] = &[
    // 2: accounts get their own table (archive flag), transactions point at them by id.
    "CREATE TABLE accounts (
         id       INTEGER PRIMARY KEY,
         name     TEXT NOT NULL UNIQUE COLLATE NOCASE,
         archived INTEGER NOT NULL DEFAULT 0
     );
     INSERT OR IGNORE INTO accounts (name) SELECT DISTINCT account FROM transactions ORDER BY account;
     CREATE TABLE transactions_v2 (
         id           TEXT PRIMARY KEY,
         source       TEXT NOT NULL,
         account_id   INTEGER NOT NULL REFERENCES accounts(id),
         date         TEXT NOT NULL,
         payee        TEXT NOT NULL,
         category_id  INTEGER REFERENCES categories(id),
         memo         TEXT NOT NULL,
         amount_cents INTEGER NOT NULL
     );
     INSERT INTO transactions_v2 (id, source, account_id, date, payee, category_id, memo, amount_cents)
         SELECT t.id, t.source, a.id, t.date, t.payee, t.category_id, t.memo, t.amount_cents
         FROM transactions t JOIN accounts a ON a.name = t.account
         ORDER BY t.rowid;
     DROP TABLE transactions;
     ALTER TABLE transactions_v2 RENAME TO transactions;
     CREATE INDEX transactions_date ON transactions(date);
     CREATE INDEX transactions_category ON transactions(category_id);
     CREATE INDEX transactions_account ON transactions(account_id);",
    // 3: old account names, so imports that still use them land in the renamed or merged account.
    "CREATE TABLE account_aliases (
         name       TEXT PRIMARY KEY COLLATE NOCASE,
         account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE
     );",
    // 4: attachments. Linked by transaction id without a foreign key, so re-importing a source
    // (which deletes and re-inserts its rows) never loses them. Files live on disk, stored under
    // their SHA-256, so the same document attached twice is stored once.
    "CREATE TABLE attachments (
         id      INTEGER PRIMARY KEY,
         tx_id   TEXT NOT NULL,
         file    TEXT NOT NULL,
         name    TEXT NOT NULL,
         bytes   INTEGER NOT NULL,
         sha256  TEXT NOT NULL,
         added   TEXT NOT NULL,
         UNIQUE (tx_id, sha256)
     );
     CREATE INDEX attachments_tx ON attachments(tx_id);",
    // 5: budget. A plan per category per month, never overwritten by actuals; notes per month
    // (category 0) or per category and month; scheduled bills; budget kind and rollover per
    // category ('' = decided by the name, see budget::kind_of).
    "ALTER TABLE categories ADD COLUMN budget_kind TEXT NOT NULL DEFAULT '';
     ALTER TABLE categories ADD COLUMN rollover INTEGER NOT NULL DEFAULT 0;
     CREATE TABLE budget_plans (
         month       TEXT NOT NULL,
         category_id INTEGER NOT NULL REFERENCES categories(id) ON DELETE CASCADE,
         cents       INTEGER NOT NULL,
         PRIMARY KEY (month, category_id)
     );
     CREATE TABLE budget_notes (
         month       TEXT NOT NULL,
         category_id INTEGER NOT NULL,
         text        TEXT NOT NULL,
         PRIMARY KEY (month, category_id)
     );
     CREATE TABLE bills (
         id           INTEGER PRIMARY KEY,
         name         TEXT NOT NULL,
         account_id   INTEGER REFERENCES accounts(id),
         category_id  INTEGER REFERENCES categories(id),
         amount_cents INTEGER NOT NULL,
         every        TEXT NOT NULL CHECK (every IN ('week', 'month', 'year')),
         interval     INTEGER NOT NULL DEFAULT 1,
         start        TEXT NOT NULL,
         until        TEXT,
         match        TEXT NOT NULL DEFAULT ''
     );",
    // 6: the order of groups and categories, set by the user. Groups get their own table so
    // one can exist before its first category (see order.rs).
    "CREATE TABLE category_groups (
         id         INTEGER PRIMARY KEY,
         name       TEXT NOT NULL UNIQUE COLLATE NOCASE,
         sort_order INTEGER NOT NULL DEFAULT 0
     );
     ALTER TABLE categories ADD COLUMN sort_order INTEGER NOT NULL DEFAULT 0;",
    // 7: cash flow. A bill can settle a shared account (its amount is then estimated); the
    // categories shared through such an account, with an optional usual amount per month; how
    // far a payment may land from a bill's date; the lowest balance wanted per account.
    "ALTER TABLE bills ADD COLUMN settles_account_id INTEGER REFERENCES accounts(id);
     ALTER TABLE bills ADD COLUMN window_days INTEGER;
     CREATE TABLE shared_categories (
         account_id  INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
         category_id INTEGER NOT NULL REFERENCES categories(id) ON DELETE CASCADE,
         usual_cents INTEGER,
         PRIMARY KEY (account_id, category_id)
     );
     ALTER TABLE accounts ADD COLUMN min_balance_cents INTEGER;",
    // 8: a bill can pay a credit card's statement: the card, and the day its statement closes.
    // The bill's own dates are when it is paid; it pays the statement closed before that.
    "ALTER TABLE bills ADD COLUMN pays_card_id INTEGER REFERENCES accounts(id);
     ALTER TABLE bills ADD COLUMN closing_day INTEGER;",
    // 9: bank imports. Each transaction keeps the bank's id for it, so a file imported twice,
    // or a row the Sheet already has, is not added again; and the bank account a file names
    // (its ACCTID) is linked to one of ours the first time it is imported.
    "ALTER TABLE transactions ADD COLUMN external_id TEXT NOT NULL DEFAULT '';
     CREATE INDEX transactions_external ON transactions(account_id, external_id);
     CREATE TABLE account_links (
         acctid     TEXT PRIMARY KEY,
         account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE
     );",
    // 10: settings (key and value), and the Splitwise groups: which account each one goes to and
    // whether to import it.
    "CREATE TABLE settings (
         key   TEXT PRIMARY KEY,
         value TEXT NOT NULL
     );
     CREATE TABLE splitwise_groups (
         group_id   INTEGER PRIMARY KEY,
         name       TEXT NOT NULL,
         account_id INTEGER REFERENCES accounts(id) ON DELETE SET NULL,
         import     INTEGER NOT NULL DEFAULT 1
     );",
    // 11: the built-in Starting Balance category takes the opening-balance rows YNAB wrote (payee
    // "Starting Balance"), which old imports filed under whatever category the row named.
    "INSERT OR IGNORE INTO categories (name) VALUES ('Starting Balance');
     UPDATE categories SET archived = 0 WHERE name = 'Starting Balance';
     UPDATE transactions SET category_id = (SELECT id FROM categories WHERE name = 'Starting Balance')
      WHERE payee = 'Starting Balance' COLLATE NOCASE;",
    // 12: which net worth group an account counts in (liquid, investments, resp, excluded).
    "ALTER TABLE accounts ADD COLUMN worth_group TEXT NOT NULL DEFAULT 'liquid';",
    // 13: an account can be left out of net worth on its own; that replaces an "excluded" group.
    "ALTER TABLE accounts ADD COLUMN worth_counted INTEGER NOT NULL DEFAULT 1;
     UPDATE accounts SET worth_counted = 0, worth_group = 'liquid' WHERE worth_group = 'excluded';",
    // 14: the two sides of a transfer point at each other. Existing transfers are paired by
    // `Db::pair_transfers` right after this migration.
    "ALTER TABLE transactions ADD COLUMN transfer_id TEXT;
     CREATE INDEX transactions_transfer ON transactions(transfer_id);",
    // 15: settle-ups are named in Settings; a database whose settle-ups already carry other
    // names keeps them (they were "Paguei"/"Pagou" before names could be set).
    "INSERT OR IGNORE INTO settings (key, value)
       SELECT 'splitwise.payment_sent', 'Paguei' WHERE EXISTS (SELECT 1 FROM transactions WHERE payee = 'Paguei');
     INSERT OR IGNORE INTO settings (key, value)
       SELECT 'splitwise.payment_received', 'Pagou' WHERE EXISTS (SELECT 1 FROM transactions WHERE payee = 'Pagou');",
    // 16: the parts of a split point at the transaction they split (see `splits`).
    "ALTER TABLE transactions ADD COLUMN split_of TEXT;
     CREATE INDEX transactions_split ON transactions(split_of);",
    // 17: the date, payee, memo or amount was changed by hand after the row came in.
    "ALTER TABLE transactions ADD COLUMN edited INTEGER NOT NULL DEFAULT 0;",
    // 18: a category can be budgeted for the year as a whole: one amount per year. Its monthly
    // plans stay stored but unused, so switching it back to monthly brings them back.
    "ALTER TABLE categories ADD COLUMN yearly INTEGER NOT NULL DEFAULT 0;
     CREATE TABLE year_plans (
         year        INTEGER NOT NULL,
         category_id INTEGER NOT NULL REFERENCES categories(id) ON DELETE CASCADE,
         cents       INTEGER NOT NULL,
         PRIMARY KEY (year, category_id)
     );",
    // 19: labels, put on transactions by hand to group them by event (see labels.rs). Linked by
    // transaction id without a foreign key, like attachments, so re-importing keeps them.
    "CREATE TABLE labels (
         id   INTEGER PRIMARY KEY,
         name TEXT NOT NULL UNIQUE COLLATE NOCASE
     );
     CREATE TABLE tx_labels (
         tx_id    TEXT NOT NULL,
         label_id INTEGER NOT NULL REFERENCES labels(id) ON DELETE CASCADE,
         PRIMARY KEY (tx_id, label_id)
     );
     CREATE INDEX tx_labels_label ON tx_labels(label_id);",
    // 20: a bill's amount set by hand for one of its dates (an e-bill that came in lower, a
    // month with nothing to pay); 0 means nothing is due that time.
    "CREATE TABLE bill_amounts (
         bill_id      INTEGER NOT NULL REFERENCES bills(id) ON DELETE CASCADE,
         due          TEXT NOT NULL,
         amount_cents INTEGER NOT NULL,
         PRIMARY KEY (bill_id, due)
     );",
    // 21: attachment files on their own, so a file can be kept without a transaction (a receipt
    // that comes before its bank row, a file taken off its last transaction). `attachments` now
    // only links a file to a transaction; link ids are kept, files take the first link's name.
    "CREATE TABLE files (
         id      INTEGER PRIMARY KEY,
         file    TEXT NOT NULL,
         name    TEXT NOT NULL,
         bytes   INTEGER NOT NULL,
         sha256  TEXT NOT NULL UNIQUE,
         added   TEXT NOT NULL
     );
     INSERT INTO files (file, name, bytes, sha256, added)
         SELECT file, name, bytes, sha256, added FROM attachments a
         WHERE a.id = (SELECT MIN(b.id) FROM attachments b WHERE b.sha256 = a.sha256)
         ORDER BY a.id;
     CREATE TABLE attachments_v2 (
         id      INTEGER PRIMARY KEY,
         tx_id   TEXT NOT NULL,
         file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
         added   TEXT NOT NULL,
         UNIQUE (tx_id, file_id)
     );
     INSERT INTO attachments_v2 (id, tx_id, file_id, added)
         SELECT a.id, a.tx_id, f.id, a.added FROM attachments a JOIN files f ON f.sha256 = a.sha256;
     DROP TABLE attachments;
     ALTER TABLE attachments_v2 RENAME TO attachments;
     CREATE INDEX attachments_tx ON attachments(tx_id);
     CREATE INDEX attachments_file ON attachments(file_id);",
    // 22: links between transactions, put on by hand (see links.rs). One row per pair, the lower
    // id first; by transaction id without a foreign key, like labels.
    "CREATE TABLE tx_links (
         a TEXT NOT NULL,
         b TEXT NOT NULL,
         PRIMARY KEY (a, b),
         CHECK (a < b)
     );
     CREATE INDEX tx_links_b ON tx_links(b);",
];

const SCHEMA_VERSION: i32 = 1 + MIGRATIONS.len() as i32;

/// A transaction as an importer produces it: the category is a name, resolved on insert.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTx {
    pub id: String,
    pub source: String,
    pub account: String,
    /// ISO date, YYYY-MM-DD.
    pub date: String,
    pub payee: String,
    pub category: String,
    pub memo: String,
    pub amount_cents: i64,
    /// The bank's id for it (an OFX FITID or the Sheet's Transaction ID, leading zeros
    /// stripped); "" when there is none. Unique per account: an import skips ids it already has.
    pub external_id: String,
}

/// A stored transaction; `category` is the current name ("" when uncategorised).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Tx {
    pub id: String,
    pub source: String,
    pub account: String,
    pub date: String,
    pub payee: String,
    pub category_id: Option<i64>,
    pub category: String,
    pub memo: String,
    pub amount_cents: i64,
    /// Date, payee, memo or amount changed by hand (`update_transaction`); a category is not.
    pub edited: bool,
}

/// Moves money between the user's own accounts. Built in: always present, never archived,
/// renamed or merged into, and not listed on the Categories page.
pub const TRANSFER: &str = "Transfer";

/// An account's balance when its history starts. Built in like Transfer, and never income or
/// spending. Rows whose payee is "Starting Balance" (as YNAB writes them) land here on import.
pub const STARTING_BALANCE: &str = "Starting Balance";

const BUILT_IN: [&str; 2] = [TRANSFER, STARTING_BALANCE];

/// Money that comes in. Every database has it from the start, and it stays: it can hold
/// others (Income:Salary) but cannot be renamed, archived or deleted. Unlike Transfer and
/// Starting Balance it is part of the budget.
pub const INCOME: &str = "Income";

/// Categories every database has and keeps: the built-in ones and Income.
pub fn is_protected(name: &str) -> bool {
    is_built_in(name) || name.eq_ignore_ascii_case(INCOME)
}

pub fn is_built_in(name: &str) -> bool {
    BUILT_IN.iter().any(|b| name.eq_ignore_ascii_case(b))
}

/// The category an imported row goes under: its own, unless it is an opening balance.
fn import_category(tx: &NewTx) -> &str {
    if tx.payee.trim().eq_ignore_ascii_case(STARTING_BALANCE) { STARTING_BALANCE } else { &tx.category }
}

/// Category group for one-off movements of wealth (a home sale, shares sold, a separation): like
/// Transfer, never income or spending.
pub const EQUITY_GROUP: &str = "Equity";

/// True for categories left out of budgets and of money in/out totals.
pub fn is_non_budget(category: &str) -> bool {
    is_built_in(category)
        || category.eq_ignore_ascii_case(SPLIT)
        || category.split_once(':').is_some_and(|(group, _)| group.trim().eq_ignore_ascii_case(EQUITY_GROUP))
}

/// The parent row of a split transaction; its parts carry the real categories. Left out of
/// balances, as in most spreadsheets.
pub const SPLIT: &str = "Split";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub id: i64,
    pub name: String,
    pub archived: bool,
    pub tx_count: i64,
    pub balance_cents: i64,
    /// Date of the newest transaction; None for an account without any.
    pub last_date: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Category {
    pub id: i64,
    pub name: String,
    pub archived: bool,
    pub tx_count: i64,
    pub built_in: bool,
    /// Kept in every database: can't be renamed, archived or deleted (built in, or Income).
    pub protected: bool,
}

/// A stored file, attached to transactions or to none. `file` is relative to the attachments
/// folder.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Attachment {
    pub id: i64,
    /// The transactions it is attached to, in the order they got it; empty when unattached.
    pub tx_ids: Vec<String>,
    pub file: String,
    /// The original file name, shown to the user.
    pub name: String,
    pub bytes: i64,
    pub sha256: String,
    /// When it was added, RFC 3339.
    pub added: String,
}

/// Now, local time, as RFC 3339: when a file was stored or attached.
fn now() -> String {
    chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
}

fn sha256_file(path: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut f = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// A correction to one imported transaction; see [`Db::apply_override`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Override {
    pub source: Option<String>,
    pub account: String,
    /// ISO date.
    pub date: String,
    pub amount_cents: i64,
    pub payee_contains: Option<String>,
    pub action: OverrideAction,
    /// Appended to the memo, explaining the correction.
    pub memo: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverrideAction {
    /// Leave the row out (a duplicate of a row from another source).
    Exclude,
    Set { category: Option<String>, payee: Option<String>, amount_cents: Option<i64> },
}

#[derive(Debug, PartialEq, Eq)]
pub enum Rename {
    Done,
    /// The new name belongs to another category; nothing changed. Call again with
    /// `allow_merge` to move the transactions there and delete this category.
    WouldMerge { into_id: i64, into_name: String, moving: i64 },
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ImportStats {
    pub inserted: usize,
    /// Rows left out because another source already holds the same bank transaction.
    pub skipped: usize,
    /// (name in the source, existing category it was filed under) where only the case differed.
    pub case_variants: Vec<(String, String)>,
}

pub struct Db {
    pub(crate) conn: Connection,
}

fn fingerprint(conn: &Connection) -> Result<String> {
    use rusqlite::types::ValueRef;
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    h.update(version.to_le_bytes());
    let mut stmt = conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name")?;
    let tables: Vec<String> = stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    for table in tables {
        h.update(b"\0table\0");
        h.update(table.as_bytes());
        let mut stmt = conn.prepare(&format!("SELECT * FROM \"{}\" ORDER BY rowid", table.replace('"', "\"\"")))?;
        let n = stmt.column_count();
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            h.update(b"\0row");
            for i in 0..n {
                // A tag per type, then a length for text and blobs, so values cannot run together.
                match row.get_ref(i)? {
                    ValueRef::Null => h.update([0u8]),
                    ValueRef::Integer(v) => {
                        h.update([1u8]);
                        h.update(v.to_le_bytes());
                    }
                    ValueRef::Real(v) => {
                        h.update([2u8]);
                        h.update(v.to_le_bytes());
                    }
                    ValueRef::Text(t) => {
                        h.update([3u8]);
                        h.update((t.len() as u64).to_le_bytes());
                        h.update(t);
                    }
                    ValueRef::Blob(b) => {
                        h.update([4u8]);
                        h.update((b.len() as u64).to_le_bytes());
                        h.update(b);
                    }
                }
            }
        }
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn valid_name(name: &str) -> Result<String> {
    let name = name.trim();
    ensure!(!name.is_empty(), "a category needs a name");
    ensure!(name.chars().count() <= 100, "category names are limited to 100 characters");
    Ok(name.to_string())
}

/// Finds the category a name refers to (its own name, or an old name), creating it if new.
/// The structural "Split" parent category is created archived, so it is never offered.
fn resolve_category(conn: &Connection, name: &str, stats: &mut ImportStats) -> Result<Option<i64>> {
    let name = name.trim();
    if name.is_empty() {
        return Ok(None);
    }
    if let Some((id, stored)) = conn
        .query_row("SELECT id, name FROM categories WHERE name = ?1", params![name], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })
        .optional()?
    {
        if stored != name && !stats.case_variants.iter().any(|(n, _)| n == name) {
            stats.case_variants.push((name.to_string(), stored));
        }
        return Ok(Some(id));
    }
    if let Some(id) = conn
        .query_row("SELECT category_id FROM category_aliases WHERE name = ?1", params![name], |r| r.get(0))
        .optional()?
    {
        return Ok(Some(id));
    }
    conn.execute(
        "INSERT INTO categories (name, archived, sort_order) VALUES (?1, ?2, (SELECT COALESCE(MAX(sort_order), -1) + 1 FROM categories))",
        params![name, name.eq_ignore_ascii_case(SPLIT)],
    )?;
    Ok(Some(conn.last_insert_rowid()))
}

/// Selects a file with its transactions, for `attachment_row`.
const FILE_COLUMNS: &str = "SELECT f.id, (SELECT group_concat(tx_id, char(31)) FROM (SELECT tx_id FROM attachments WHERE file_id = f.id ORDER BY id)),
            f.file, f.name, f.bytes, f.sha256, f.added FROM files f";

fn attachment_row(r: &rusqlite::Row) -> rusqlite::Result<Attachment> {
    let tx_ids: Option<String> = r.get(1)?;
    Ok(Attachment {
        id: r.get(0)?,
        tx_ids: tx_ids.map(|t| t.split('\u{1f}').map(str::to_string).collect()).unwrap_or_default(),
        file: r.get(2)?,
        name: r.get(3)?,
        bytes: r.get(4)?,
        sha256: r.get(5)?,
        added: r.get(6)?,
    })
}

/// Finds the account a name refers to, ignoring case, creating it if new.
fn resolve_account(conn: &Connection, name: &str) -> Result<i64> {
    let name = name.trim();
    ensure!(!name.is_empty(), "a transaction needs an account");
    if let Some(id) = conn.query_row("SELECT id FROM accounts WHERE name = ?1", params![name], |r| r.get(0)).optional()? {
        return Ok(id);
    }
    if let Some(id) =
        conn.query_row("SELECT account_id FROM account_aliases WHERE name = ?1", params![name], |r| r.get(0)).optional()?
    {
        return Ok(id);
    }
    conn.execute("INSERT INTO accounts (name) VALUES (?1)", params![name])?;
    Ok(conn.last_insert_rowid())
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        conn.execute_batch("PRAGMA journal_mode = WAL;")?;
        Self::init(conn)
    }

    /// Opens the database for reading only (another computer has it, or Dropbox is not reachable):
    /// every change is refused by SQLite itself.
    pub fn open_read_only(path: &Path) -> Result<Self> {
        use rusqlite::OpenFlags;
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_URI)
            .with_context(|| format!("opening {}", path.display()))?;
        let version: i32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        ensure!(version == SCHEMA_VERSION, "the database is from another version of Ledgerly (schema {version}, this build reads {SCHEMA_VERSION})");
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        Ok(Self { conn })
    }

    /// How many rows this connection has changed since it was opened: a change since the last
    /// upload means there is something to upload.
    pub fn changes(&self) -> u64 {
        self.conn.total_changes()
    }

    /// Writes a consistent copy of the whole database to `dest` (one file, no WAL), for upload.
    pub fn snapshot(&self, dest: &Path) -> Result<()> {
        if dest.exists() {
            std::fs::remove_file(dest)?;
        }
        self.conn.execute("VACUUM INTO ?1", params![dest.to_string_lossy()])?;
        Ok(())
    }

    /// What the database holds, as a SHA-256 over every row of every table (in rowid order) and
    /// the schema version: the same for a copy made with `snapshot`, different after any change.
    /// The sync compares it with the last copy sent to or taken from Dropbox, to notice changes
    /// made while not syncing (by an older Ledgerly, say).
    pub fn fingerprint(&self) -> Result<String> {
        fingerprint(&self.conn)
    }

    /// `fingerprint` of the database file at `path`, read-only and whatever its schema version.
    pub fn fingerprint_file(path: &Path) -> Result<String> {
        use rusqlite::OpenFlags;
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
            .with_context(|| format!("opening {}", path.display()))?;
        fingerprint(&conn)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> Result<Self> {
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        let mut version: i32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        let opened_at = version;
        if version == 0 {
            // Version 0 is the Phase 0 spike layout (category stored as text). Spike databases are
            // rebuilt with `ledgerly spike-load`, so they are dropped instead of migrated.
            conn.execute_batch(
                "DROP TABLE IF EXISTS transactions;
                 DROP TABLE IF EXISTS category_aliases;
                 DROP TABLE IF EXISTS categories;",
            )?;
            conn.execute_batch(SCHEMA_V1)?;
            conn.pragma_update(None, "user_version", 1)?;
            version = 1;
        }
        ensure!(version <= SCHEMA_VERSION, "database schema {version} is newer than this build ({SCHEMA_VERSION})");
        while version < SCHEMA_VERSION {
            let t = conn.transaction()?;
            t.execute_batch(MIGRATIONS[version as usize - 1])
                .with_context(|| format!("migrating the database to version {}", version + 1))?;
            t.pragma_update(None, "user_version", version + 1)?;
            t.commit()?;
            version += 1;
        }
        for name in BUILT_IN.into_iter().chain([INCOME]) {
            conn.execute("INSERT OR IGNORE INTO categories (name) VALUES (?1)", params![name])?;
            conn.execute("UPDATE categories SET archived = 0 WHERE name = ?1", params![name])?;
        }
        let mut db = Self { conn };
        if (1..14).contains(&opened_at) || opened_at == 0 {
            db.pair_transfers().context("pairing the existing transfers")?;
        }
        Ok(db)
    }

    /// Writes a consistent copy of the database (including WAL contents) to `path`.
    pub fn copy_to(&self, path: &Path) -> Result<()> {
        if path.exists() {
            std::fs::remove_file(path)?;
        }
        self.conn.execute("VACUUM INTO ?1", params![path.to_string_lossy()])?;
        Ok(())
    }

    /// Replaces every row of `source` with `txs` in one transaction.
    pub fn replace_source(&mut self, source: &str, txs: &[NewTx]) -> Result<ImportStats> {
        let t = self.conn.transaction()?;
        let mut stats = ImportStats::default();
        t.execute("DELETE FROM transactions WHERE source = ?1", params![source])?;
        {
            let mut stmt = t.prepare(
                "INSERT INTO transactions (id, source, account_id, date, payee, category_id, memo, amount_cents, external_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            )?;
            let mut elsewhere = t.prepare("SELECT 1 FROM transactions WHERE account_id = ?1 AND external_id = ?2 AND source <> ?3 LIMIT 1")?;
            for tx in txs {
                let category_id = resolve_category(&t, import_category(tx), &mut stats)?;
                let account_id = resolve_account(&t, &tx.account)?;
                // A row another source (a bank import) already holds stays as it is there.
                if !tx.external_id.is_empty() && elsewhere.exists(params![account_id, tx.external_id, tx.source])? {
                    stats.skipped += 1;
                    continue;
                }
                stats.inserted += stmt
                    .execute(params![tx.id, tx.source, account_id, tx.date, tx.payee, category_id, tx.memo, tx.amount_cents, tx.external_id])
                    .with_context(|| format!("inserting {tx:?}"))?;
            }
        }
        t.commit()?;
        Ok(stats)
    }

    /// The Ledgerly account a bank account (its ACCTID) is linked to.
    pub fn account_link(&self, acctid: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT a.name FROM account_links l JOIN accounts a ON a.id = l.account_id WHERE l.acctid = ?1",
                params![acctid.trim()],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn set_account_link(&self, acctid: &str, account: &str) -> Result<()> {
        let id = self.account_id(account)?.with_context(|| format!("account \"{account}\" not found"))?;
        self.conn.execute(
            "INSERT INTO account_links (acctid, account_id) VALUES (?1, ?2) ON CONFLICT (acctid) DO UPDATE SET account_id = excluded.account_id",
            params![acctid.trim(), id],
        )?;
        Ok(())
    }

    /// Sets the bank id of stored rows: (transaction id, bank id). Returns how many changed.
    pub fn set_external_ids(&mut self, pairs: &[(String, String)]) -> Result<usize> {
        let t = self.conn.transaction()?;
        let mut n = 0;
        {
            let mut stmt = t.prepare("UPDATE transactions SET external_id = ?2 WHERE id = ?1 AND external_id <> ?2")?;
            for (id, ext) in pairs {
                n += stmt.execute(params![id, ext])?;
            }
        }
        t.commit()?;
        Ok(n)
    }

    /// The bank ids the account already holds.
    pub fn external_ids(&self, account: &str) -> Result<std::collections::HashSet<String>> {
        let Some(id) = self.account_id(account)? else { return Ok(Default::default()) };
        let mut stmt = self.conn.prepare("SELECT external_id FROM transactions WHERE account_id = ?1 AND external_id <> ''")?;
        let rows = stmt.query_map(params![id], |r| r.get(0))?;
        rows.collect::<rusqlite::Result<_>>().map_err(Into::into)
    }

    /// Adds bank or Splitwise transactions, leaving out those whose id the account already holds
    /// (and ids already in the database). A row typed by hand (no import id) with the same amount
    /// within a week is taken over instead of added next to it: it gets the import id, and its
    /// category, text and transfer link stay. Returns how many were added or taken over.
    pub fn import_new(&mut self, txs: &[NewTx]) -> Result<usize> {
        let t = self.conn.transaction()?;
        let mut added = 0;
        {
            let mut stats = ImportStats::default();
            let mut insert = t.prepare(
                "INSERT OR IGNORE INTO transactions (id, source, account_id, date, payee, category_id, memo, amount_cents, external_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            )?;
            let mut have = t.prepare("SELECT 1 FROM transactions WHERE account_id = ?1 AND external_id = ?2 LIMIT 1")?;
            let mut taken = std::collections::HashSet::new();
            for tx in txs {
                let account_id = resolve_account(&t, &tx.account)?;
                if !tx.external_id.is_empty() && have.exists(params![account_id, tx.external_id])? {
                    continue;
                }
                if !tx.external_id.is_empty()
                    && let Some(a) = crate::transfers::find_adoptable(&t, account_id, &tx.date, tx.amount_cents, &taken)?
                {
                    // A bank's date is when the money moved; a Splitwise date is only the day the
                    // expense was entered, so the typed date stays.
                    let date = if tx.source == "ofx" { tx.date.as_str() } else { a.date.as_str() };
                    t.execute(
                        "UPDATE transactions SET external_id = ?2, source = ?3, date = ?4, edited = 0,
                           memo = CASE WHEN memo = '' THEN ?5 ELSE memo END WHERE id = ?1",
                        params![a.id, tx.external_id, tx.source, date, tx.memo],
                    )?;
                    t.execute("UPDATE transactions SET date = ?2 WHERE split_of = ?1", params![a.id, date])?;
                    taken.insert(a.id);
                    added += 1;
                    continue;
                }
                let category_id = resolve_category(&t, import_category(tx), &mut stats)?;
                added += insert.execute(params![
                    tx.id, tx.source, account_id, tx.date, tx.payee, category_id, tx.memo, tx.amount_cents, tx.external_id
                ])?;
            }
        }
        t.commit()?;
        Ok(added)
    }

    /// All transactions, newest first.
    pub fn all_transactions(&self) -> Result<Vec<Tx>> {
        let mut stmt = self.conn.prepare(
            "SELECT t.id, t.source, a.name, t.date, t.payee, t.category_id, COALESCE(c.name, ''), t.memo, t.amount_cents, t.edited
             FROM transactions t JOIN accounts a ON a.id = t.account_id
             LEFT JOIN categories c ON c.id = t.category_id
             ORDER BY t.date DESC, t.rowid",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(Tx {
                id: r.get(0)?,
                source: r.get(1)?,
                account: r.get(2)?,
                date: r.get(3)?,
                payee: r.get(4)?,
                category_id: r.get(5)?,
                category: r.get(6)?,
                memo: r.get(7)?,
                amount_cents: r.get(8)?,
                edited: r.get(9)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
    }

    /// Every category with its transaction count, by name.
    pub fn categories(&self) -> Result<Vec<Category>> {
        let mut stmt = self.conn.prepare(
            "SELECT c.id, c.name, c.archived, COUNT(t.id)
             FROM categories c LEFT JOIN transactions t ON t.category_id = c.id
             GROUP BY c.id ORDER BY c.name COLLATE NOCASE",
        )?;
        let rows = stmt.query_map([], |r| {
            let name: String = r.get(1)?;
            Ok(Category { id: r.get(0)?, built_in: is_built_in(&name), protected: is_protected(&name), name, archived: r.get(2)?, tx_count: r.get(3)? })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
    }

    /// Every account with its balance (split parents left out), by name.
    pub fn accounts(&self) -> Result<Vec<Account>> {
        let mut stmt = self.conn.prepare(
            "SELECT a.id, a.name, a.archived, COUNT(t.id),
                    COALESCE(SUM(CASE WHEN c.name = ?1 THEN 0 ELSE t.amount_cents END), 0), MAX(t.date)
             FROM accounts a
             LEFT JOIN transactions t ON t.account_id = a.id
             LEFT JOIN categories c ON c.id = t.category_id
             GROUP BY a.id ORDER BY a.name COLLATE NOCASE",
        )?;
        let rows = stmt.query_map(params![SPLIT], |r| {
            Ok(Account {
                id: r.get(0)?,
                name: r.get(1)?,
                archived: r.get(2)?,
                tx_count: r.get(3)?,
                balance_cents: r.get(4)?,
                last_date: r.get(5)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
    }

    pub fn account_aliases(&self, id: i64) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare("SELECT name FROM account_aliases WHERE account_id = ?1 ORDER BY name")?;
        let rows = stmt.query_map(params![id], |r| r.get(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
    }

    /// The account a name refers to (ignoring case, or by an old name), created if new: its name.
    pub fn add_account(&self, name: &str) -> Result<String> {
        let id = resolve_account(&self.conn, name)?;
        Ok(self.conn.query_row("SELECT name FROM accounts WHERE id = ?1", params![id], |r| r.get(0))?)
    }

    fn account_id(&self, name: &str) -> Result<Option<i64>> {
        Ok(self.conn.query_row("SELECT id FROM accounts WHERE name = ?1", params![name.trim()], |r| r.get(0)).optional()?)
    }

    /// Renames an account; the old name becomes an alias. If the new name is another account,
    /// nothing changes unless `allow_merge`, which moves every transaction there and deletes this
    /// one. The merged account keeps its own archive flag.
    pub fn rename_account(&mut self, id: i64, new_name: &str, allow_merge: bool) -> Result<Rename> {
        let new_name = new_name.trim().to_string();
        ensure!(!new_name.is_empty(), "an account needs a name");
        let old_name: String = self
            .conn
            .query_row("SELECT name FROM accounts WHERE id = ?1", params![id], |r| r.get(0))
            .optional()?
            .with_context(|| format!("account {id} not found"))?;
        if new_name == old_name {
            return Ok(Rename::Done);
        }
        let other = self
            .conn
            .query_row("SELECT id, name FROM accounts WHERE name = ?1 AND id <> ?2", params![new_name, id], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })
            .optional()?;
        let t = self.conn.transaction()?;
        if let Some((into_id, into_name)) = other {
            if !allow_merge {
                let moving = t.query_row("SELECT COUNT(*) FROM transactions WHERE account_id = ?1", params![id], |r| r.get(0))?;
                return Ok(Rename::WouldMerge { into_id, into_name, moving });
            }
            t.execute("UPDATE transactions SET account_id = ?2 WHERE account_id = ?1", params![id, into_id])?;
            t.execute("UPDATE account_aliases SET account_id = ?2 WHERE account_id = ?1", params![id, into_id])?;
            t.execute("UPDATE bills SET account_id = ?2 WHERE account_id = ?1", params![id, into_id])?;
            t.execute("UPDATE bills SET settles_account_id = ?2 WHERE settles_account_id = ?1", params![id, into_id])?;
            t.execute("UPDATE bills SET pays_card_id = ?2 WHERE pays_card_id = ?1", params![id, into_id])?;
            t.execute("UPDATE account_links SET account_id = ?2 WHERE account_id = ?1", params![id, into_id])?;
            t.execute("UPDATE splitwise_groups SET account_id = ?2 WHERE account_id = ?1", params![id, into_id])?;
            t.execute("UPDATE OR IGNORE shared_categories SET account_id = ?2 WHERE account_id = ?1", params![id, into_id])?;
            t.execute("DELETE FROM accounts WHERE id = ?1", params![id])?;
            t.execute("INSERT OR REPLACE INTO account_aliases (name, account_id) VALUES (?1, ?2)", params![old_name, into_id])?;
        } else {
            t.execute("UPDATE accounts SET name = ?2 WHERE id = ?1", params![id, new_name])?;
            t.execute("DELETE FROM account_aliases WHERE name = ?1", params![new_name])?;
            if !old_name.eq_ignore_ascii_case(&new_name) {
                t.execute("INSERT OR REPLACE INTO account_aliases (name, account_id) VALUES (?1, ?2)", params![old_name, id])?;
            }
        }
        t.commit()?;
        Ok(Rename::Done)
    }

    /// Folds account `from` into `into` (both by name), keeping `from` as an alias. Safe to repeat:
    /// once merged, `from` only exists as an alias and nothing happens. Returns true if it merged.
    pub fn merge_account(&mut self, from: &str, into: &str) -> Result<bool> {
        let into_id = self.account_id(into)?.with_context(|| format!("account \"{into}\" not found"))?;
        match self.account_id(from)? {
            Some(from_id) if from_id != into_id => {
                self.rename_account(from_id, into, true)?;
                Ok(true)
            }
            _ => {
                self.conn.execute(
                    "INSERT OR IGNORE INTO account_aliases (name, account_id) VALUES (?1, ?2)",
                    params![from.trim(), into_id],
                )?;
                Ok(false)
            }
        }
    }

    /// Archived accounts keep their transactions; the app leaves them out of its totals. Only
    /// an account with a zero balance can be archived, so no money drops out of the totals.
    pub fn set_account_archived(&self, id: i64, archived: bool) -> Result<()> {
        let account = self.accounts()?.into_iter().find(|a| a.id == id).with_context(|| format!("account {id} not found"))?;
        if archived && account.balance_cents != 0 {
            let sign = if account.balance_cents < 0 { "−" } else { "" };
            bail!(
                "\"{}\" has a balance of {sign}${}; only accounts at $0.00 can be archived",
                account.name,
                crate::money::format_cents(account.balance_cents.abs())
            );
        }
        self.conn.execute("UPDATE accounts SET archived = ?2 WHERE id = ?1", params![id, archived])?;
        Ok(())
    }

    /// Applies one correction to exactly one stored transaction, picked by account, date and
    /// amount (and, when given, source and a payee fragment). Corrections live in files outside
    /// the database and are re-applied after every import, so the sources themselves stay as
    /// they are. Returns the id of the transaction it touched.
    pub fn apply_override(&mut self, o: &Override) -> Result<String> {
        let account_id = self.account_id(&o.account)?.or(
            self.conn
                .query_row("SELECT account_id FROM account_aliases WHERE name = ?1", params![o.account.trim()], |r| r.get(0))
                .optional()?,
        );
        let account_id = account_id.with_context(|| format!("override: account \"{}\" not found", o.account))?;
        let mut stmt = self.conn.prepare(
            "SELECT id, payee, memo, source FROM transactions WHERE account_id = ?1 AND date = ?2 AND amount_cents = ?3",
        )?;
        let candidates: Vec<(String, String, String, String)> = stmt
            .query_map(params![account_id, o.date, o.amount_cents], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<_>>()?;
        drop(stmt);
        let matching: Vec<_> = candidates
            .into_iter()
            .filter(|(_, payee, _, source)| {
                o.payee_contains.as_ref().is_none_or(|p| payee.to_lowercase().contains(&p.to_lowercase()))
                    && o.source.as_ref().is_none_or(|s| source == s)
            })
            .collect();
        let describe = || format!("{} {} {} {:?}", o.account, o.date, o.amount_cents, o.payee_contains);
        ensure!(!matching.is_empty(), "override matches no transaction: {}", describe());
        ensure!(matching.len() == 1, "override matches {} transactions: {}", matching.len(), describe());
        let (id, _, memo, _) = matching.into_iter().next().unwrap();
        let note = |m: &str| match &o.memo {
            Some(n) if !m.contains(n.as_str()) => if m.is_empty() { n.clone() } else { format!("{m} · {n}") },
            _ => m.to_string(),
        };
        match &o.action {
            OverrideAction::Exclude => {
                self.conn.execute("DELETE FROM transactions WHERE id = ?1", params![id])?;
            }
            OverrideAction::Set { category, payee, amount_cents } => {
                let t = self.conn.transaction()?;
                if let Some(c) = category {
                    let cat = resolve_category(&t, c, &mut ImportStats::default())?;
                    t.execute("UPDATE transactions SET category_id = ?2 WHERE id = ?1", params![id, cat])?;
                }
                if let Some(p) = payee {
                    t.execute("UPDATE transactions SET payee = ?2 WHERE id = ?1", params![id, p])?;
                }
                if let Some(a) = amount_cents {
                    t.execute("UPDATE transactions SET amount_cents = ?2 WHERE id = ?1", params![id, a])?;
                }
                t.execute("UPDATE transactions SET memo = ?2 WHERE id = ?1", params![id, note(&memo)])?;
                t.commit()?;
            }
        }
        Ok(id)
    }

    /// Copies `src` into the attachments folder `store`, attached to nothing yet. A file
    /// already stored (same content) is returned as it is.
    pub fn store_file(&self, store: &Path, src: &Path) -> Result<Attachment> {
        ensure!(src.is_file(), "{} is not a file", src.display());
        let sha = sha256_file(src)?;
        let ext = src
            .extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .filter(|e| e.len() <= 8 && e.chars().all(|c| c.is_ascii_alphanumeric()));
        let file = match &ext {
            Some(e) => format!("{}/{sha}.{e}", &sha[..2]),
            None => format!("{}/{sha}", &sha[..2]),
        };
        let existing: Option<String> = self.conn.query_row("SELECT file FROM files WHERE sha256 = ?1", params![sha], |r| r.get(0)).optional()?;
        let file = existing.unwrap_or(file);
        let dest = store.join(&file);
        if !dest.exists() {
            let dir = dest.parent().expect("has a parent");
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
            // Copy under a temporary name first, so a half-written file never looks complete.
            let tmp = dir.join(format!(".{sha}.part"));
            std::fs::copy(src, &tmp).with_context(|| format!("copying {}", src.display()))?;
            std::fs::rename(&tmp, &dest)?;
        }
        let name = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| file.clone());
        let bytes = std::fs::metadata(&dest)?.len() as i64;
        self.conn.execute(
            "INSERT OR IGNORE INTO files (file, name, bytes, sha256, added) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![file, name, bytes, sha, now()],
        )?;
        self.conn.query_row(&format!("{FILE_COLUMNS} WHERE f.sha256 = ?1"), params![sha], attachment_row).map_err(Into::into)
    }

    /// Copies `src` into the attachments folder `store` and attaches it to transaction `tx_id`.
    /// Attaching the same file to the same transaction again changes nothing.
    pub fn add_attachment(&self, store: &Path, tx_id: &str, src: &Path) -> Result<Attachment> {
        let a = self.store_file(store, src)?;
        self.link_attachment(a.id, tx_id)?;
        Ok(self.attachment(a.id)?.expect("just stored"))
    }

    /// Attaches stored file `id` to transaction `tx_id`; false if it already was.
    pub fn link_attachment(&self, id: i64, tx_id: &str) -> Result<bool> {
        ensure!(self.attachment(id)?.is_some(), "attachment {id} not found");
        let n = self.conn.execute("INSERT OR IGNORE INTO attachments (tx_id, file_id, added) VALUES (?1, ?2, ?3)", params![tx_id, id, now()])?;
        Ok(n > 0)
    }

    /// Takes file `id` off transaction `tx_id`. The file stays, unattached once nothing has it.
    pub fn unlink_attachment(&self, id: i64, tx_id: &str) -> Result<Attachment> {
        let n = self.conn.execute("DELETE FROM attachments WHERE file_id = ?1 AND tx_id = ?2", params![id, tx_id])?;
        ensure!(n == 1, "that file is not attached to this transaction");
        Ok(self.attachment(id)?.expect("files outlive their links"))
    }

    /// The files attached to one transaction, in the order they were attached.
    pub fn attachments(&self, tx_id: &str) -> Result<Vec<Attachment>> {
        let mut stmt = self.conn.prepare(&format!("{FILE_COLUMNS} JOIN attachments l ON l.file_id = f.id WHERE l.tx_id = ?1 ORDER BY l.id"))?;
        let rows = stmt.query_map(params![tx_id], attachment_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
    }

    pub fn attachment(&self, id: i64) -> Result<Option<Attachment>> {
        Ok(self.conn.query_row(&format!("{FILE_COLUMNS} WHERE f.id = ?1"), params![id], attachment_row).optional()?)
    }

    /// Every stored file, attached or not, oldest first.
    pub fn all_attachments(&self) -> Result<Vec<Attachment>> {
        let mut stmt = self.conn.prepare(&format!("{FILE_COLUMNS} ORDER BY f.id"))?;
        let rows = stmt.query_map([], attachment_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
    }

    /// How many attachments each transaction has (transactions without any are left out).
    pub fn attachment_counts(&self) -> Result<std::collections::HashMap<String, i64>> {
        let mut stmt = self.conn.prepare("SELECT tx_id, COUNT(*) FROM attachments GROUP BY tx_id")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<rusqlite::Result<_>>().map_err(Into::into)
    }

    /// Deletes stored file `id`: off every transaction, and off the disk.
    pub fn delete_attachment(&self, store: &Path, id: i64) -> Result<Attachment> {
        let a = self.attachment(id)?.with_context(|| format!("attachment {id} not found"))?;
        self.conn.execute("DELETE FROM attachments WHERE file_id = ?1", params![id])?;
        self.conn.execute("DELETE FROM files WHERE id = ?1", params![id])?;
        let path = store.join(&a.file);
        if path.exists() {
            std::fs::remove_file(&path).with_context(|| format!("deleting {}", path.display()))?;
        }
        Ok(a)
    }

    pub fn category_aliases(&self, id: i64) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare("SELECT name FROM category_aliases WHERE category_id = ?1 ORDER BY name")?;
        let rows = stmt.query_map(params![id], |r| r.get(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
    }

    fn category_name(&self, id: i64) -> Result<String> {
        self.conn
            .query_row("SELECT name FROM categories WHERE id = ?1", params![id], |r| r.get(0))
            .optional()?
            .with_context(|| format!("category {id} not found"))
    }

    pub fn add_category(&self, name: &str) -> Result<i64> {
        let name = valid_name(name)?;
        if let Some(existing) = self
            .conn
            .query_row("SELECT name FROM categories WHERE name = ?1", params![name], |r| r.get::<_, String>(0))
            .optional()?
        {
            bail!("\"{existing}\" already exists");
        }
        if let Some(owner) = self
            .conn
            .query_row(
                "SELECT c.name FROM category_aliases a JOIN categories c ON c.id = a.category_id WHERE a.name = ?1",
                params![name],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        {
            bail!("\"{name}\" is an old name of \"{owner}\"; rename that one instead");
        }
        // New categories go last in their group.
        self.conn.execute(
            "INSERT INTO categories (name, sort_order) VALUES (?1, (SELECT COALESCE(MAX(sort_order), -1) + 1 FROM categories))",
            params![name],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn rename_category(&mut self, id: i64, new_name: &str, allow_merge: bool) -> Result<Rename> {
        let new_name = valid_name(new_name)?;
        let old_name = self.category_name(id)?;
        if new_name == old_name {
            return Ok(Rename::Done);
        }
        ensure!(!is_built_in(&old_name), "\"{old_name}\" is built in and cannot be renamed");
        ensure!(!old_name.eq_ignore_ascii_case(INCOME), "\"{INCOME}\" is built in and cannot be renamed; add others under it, like {INCOME}:Salary");
        ensure!(!is_built_in(&new_name), "\"{new_name}\" is built in; pick another name");
        let other = self
            .conn
            .query_row("SELECT id, name FROM categories WHERE name = ?1 AND id <> ?2", params![new_name, id], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })
            .optional()?;
        if let Some((into_id, into_name)) = other {
            if !allow_merge {
                let moving = self.conn.query_row(
                    "SELECT COUNT(*) FROM transactions WHERE category_id = ?1",
                    params![id],
                    |r| r.get(0),
                )?;
                return Ok(Rename::WouldMerge { into_id, into_name, moving });
            }
            let t = self.conn.transaction()?;
            t.execute("UPDATE transactions SET category_id = ?2 WHERE category_id = ?1", params![id, into_id])?;
            t.execute("UPDATE category_aliases SET category_id = ?2 WHERE category_id = ?1", params![id, into_id])?;
            // Plans add up; notes are joined; bills follow.
            t.execute(
                "INSERT INTO budget_plans (month, category_id, cents) SELECT month, ?2, cents FROM budget_plans WHERE category_id = ?1
                 ON CONFLICT (month, category_id) DO UPDATE SET cents = cents + excluded.cents",
                params![id, into_id],
            )?;
            t.execute(
                "INSERT INTO year_plans (year, category_id, cents) SELECT year, ?2, cents FROM year_plans WHERE category_id = ?1
                 ON CONFLICT (year, category_id) DO UPDATE SET cents = cents + excluded.cents",
                params![id, into_id],
            )?;
            t.execute(
                "INSERT INTO budget_notes (month, category_id, text) SELECT month, ?2, text FROM budget_notes WHERE category_id = ?1
                 ON CONFLICT (month, category_id) DO UPDATE SET text = text || char(10) || excluded.text",
                params![id, into_id],
            )?;
            t.execute("DELETE FROM budget_notes WHERE category_id = ?1", params![id])?;
            t.execute("UPDATE bills SET category_id = ?2 WHERE category_id = ?1", params![id, into_id])?;
            t.execute("UPDATE OR IGNORE shared_categories SET category_id = ?2 WHERE category_id = ?1", params![id, into_id])?;
            t.execute("DELETE FROM categories WHERE id = ?1", params![id])?;
            t.execute(
                "INSERT OR REPLACE INTO category_aliases (name, category_id) VALUES (?1, ?2)",
                params![old_name, into_id],
            )?;
            t.commit()?;
            return Ok(Rename::Done);
        }
        let t = self.conn.transaction()?;
        t.execute("UPDATE categories SET name = ?2 WHERE id = ?1", params![id, new_name])?;
        // The new name is a real category now, so it can no longer be an alias of anything.
        t.execute("DELETE FROM category_aliases WHERE name = ?1", params![new_name])?;
        if !old_name.eq_ignore_ascii_case(&new_name) {
            t.execute(
                "INSERT OR REPLACE INTO category_aliases (name, category_id) VALUES (?1, ?2)",
                params![old_name, id],
            )?;
        }
        t.commit()?;
        Ok(Rename::Done)
    }

    pub fn set_archived(&self, id: i64, archived: bool) -> Result<()> {
        let name = self.category_name(id)?;
        ensure!(!(archived && is_protected(&name)), "\"{name}\" is built in and cannot be archived");
        let n = self.conn.execute("UPDATE categories SET archived = ?2 WHERE id = ?1", params![id, archived])?;
        ensure!(n == 1, "category {id} not found");
        Ok(())
    }

    /// Files a transaction under a category. Archived categories cannot be assigned.
    pub fn set_transaction_category(&self, tx_id: &str, category_id: i64) -> Result<()> {
        let archived: bool = self
            .conn
            .query_row("SELECT archived FROM categories WHERE id = ?1", params![category_id], |r| r.get(0))
            .optional()?
            .with_context(|| format!("category {category_id} not found"))?;
        ensure!(!archived, "\"{}\" is archived", self.category_name(category_id)?);
        // One category for the whole transaction: a split it had is taken apart.
        crate::splits::drop_parts(&self.conn, tx_id)?;
        let n = self
            .conn
            .execute("UPDATE transactions SET category_id = ?2 WHERE id = ?1", params![tx_id, category_id])?;
        ensure!(n == 1, "transaction {tx_id} not found");
        Ok(())
    }

    /// Takes a transaction's category away: it is uncategorised again (and no longer split).
    pub fn clear_transaction_category(&self, tx_id: &str) -> Result<()> {
        crate::splits::drop_parts(&self.conn, tx_id)?;
        let n = self.conn.execute("UPDATE transactions SET category_id = NULL WHERE id = ?1", params![tx_id])?;
        ensure!(n == 1, "transaction {tx_id} not found");
        Ok(())
    }

    /// Deletes a category. Its transactions and bills become uncategorised; its budget plans and
    /// notes, shared-category settings and old names go. Built-in categories stay. Returns how
    /// many transactions it had.
    pub fn delete_category(&mut self, id: i64) -> Result<usize> {
        let name = self.category_name(id)?;
        ensure!(!is_protected(&name) && !name.eq_ignore_ascii_case(SPLIT), "\"{name}\" is built in and cannot be deleted");
        let t = self.conn.transaction()?;
        let n = t.execute("UPDATE transactions SET category_id = NULL WHERE category_id = ?1", params![id])?;
        t.execute("UPDATE bills SET category_id = NULL WHERE category_id = ?1", params![id])?;
        for table in ["budget_plans", "year_plans", "budget_notes", "shared_categories", "category_aliases"] {
            t.execute(&format!("DELETE FROM {table} WHERE category_id = ?1"), params![id])?;
        }
        t.execute("DELETE FROM categories WHERE id = ?1", params![id])?;
        t.commit()?;
        Ok(n)
    }

    /// Deletes one transaction. Its attached files (and its parts') stay, unattached unless
    /// another transaction has them; returns how many it had.
    pub fn delete_transaction(&self, tx_id: &str) -> Result<usize> {
        ensure!(crate::splits::parent_of(&self.conn, tx_id)?.is_none(), "it is a part of a split; change or delete the whole transaction");
        crate::splits::drop_parts(&self.conn, tx_id)?;
        // The other side of a transfer stays, unlinked.
        self.conn.execute("UPDATE transactions SET transfer_id = NULL WHERE transfer_id = ?1", params![tx_id])?;
        self.conn.execute("DELETE FROM tx_labels WHERE tx_id = ?1", params![tx_id])?;
        crate::links::drop_links(&self.conn, tx_id)?;
        let n = self.conn.execute("DELETE FROM transactions WHERE id = ?1", params![tx_id])?;
        ensure!(n == 1, "transaction {tx_id} not found");
        Ok(self.conn.execute("DELETE FROM attachments WHERE tx_id = ?1", params![tx_id])?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tx(id: &str, date: &str, category: &str) -> NewTx {
        NewTx {
            id: id.into(),
            source: "s".into(),
            account: "A".into(),
            date: date.into(),
            payee: "P".into(),
            category: category.into(),
            memo: String::new(),
            amount_cents: -100,
            external_id: String::new(),
        }
    }

    fn cat(db: &Db, name: &str) -> Category {
        db.categories().unwrap().into_iter().find(|c| c.name == name).unwrap_or_else(|| panic!("no {name}"))
    }

    fn loaded() -> Db {
        let mut db = Db::open_in_memory().unwrap();
        db.replace_source(
            "s",
            &[
                tx("1", "2024-01-01", "Insurance:Life Insurance"),
                tx("2", "2025-01-01", "Bills:Life Insurance"),
                tx("3", "2025-02-01", "Bills:Life insurance"),
                tx("4", "2025-03-01", ""),
                tx("5", "2025-03-02", "Split"),
            ],
        )
        .unwrap();
        db
    }

    #[test]
    fn the_fingerprint_follows_the_content_not_the_file() {
        let dir = std::env::temp_dir().join(format!("ledgerly-fingerprint-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.db");
        let mut db = Db::open(&path).unwrap();
        db.replace_source("s", &[tx("1", "2024-01-05", "Food"), tx("2", "2024-01-06", "Rent")]).unwrap();
        let before = db.fingerprint().unwrap();
        // A compacted copy, the file itself, and a read-only opening all agree.
        db.snapshot(&dir.join("copy.db")).unwrap();
        assert_eq!(Db::fingerprint_file(&dir.join("copy.db")).unwrap(), before);
        assert_eq!(Db::fingerprint_file(&path).unwrap(), before);
        assert_eq!(Db::open_read_only(&path).unwrap().fingerprint().unwrap(), before);
        // Any change shows; undoing it brings the fingerprint back.
        let food = cat(&db, "Food");
        db.set_archived(food.id, true).unwrap();
        let changed = db.fingerprint().unwrap();
        assert_ne!(changed, before);
        assert_eq!(Db::fingerprint_file(&path).unwrap(), changed, "another connection sees the change too");
        db.set_archived(food.id, false).unwrap();
        assert_eq!(db.fingerprint().unwrap(), before);
        drop(db);
        // Reopening writes nothing that counts as a change.
        assert_eq!(Db::open(&path).unwrap().fingerprint().unwrap(), before);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn import_resolves_case_variants_and_counts() {
        let mut db = Db::open_in_memory().unwrap();
        let stats = db
            .replace_source("s", &[tx("1", "2025-01-01", "Bills:Life Insurance"), tx("2", "2025-02-01", "Bills:Life insurance")])
            .unwrap();
        assert_eq!(stats.inserted, 2);
        assert_eq!(stats.case_variants, vec![("Bills:Life insurance".to_string(), "Bills:Life Insurance".to_string())]);
        assert_eq!(cat(&db, "Bills:Life Insurance").tx_count, 2);
    }

    #[test]
    fn uncategorised_and_split() {
        let db = loaded();
        let all = db.all_transactions().unwrap();
        let t4 = all.iter().find(|t| t.id == "4").unwrap();
        assert_eq!((t4.category_id, t4.category.as_str()), (None, ""));
        assert!(cat(&db, "Split").archived, "the structural Split category is never offered");
    }

    #[test]
    fn balances_leave_split_parents_out() {
        let mut db = Db::open_in_memory().unwrap();
        let t = |id: &str, account: &str, category: &str, cents: i64| NewTx {
            account: account.into(),
            amount_cents: cents,
            ..tx(id, "2025-01-01", category)
        };
        db.replace_source("s", &[
            t("1", "Rewards", "Split", -3000),
            t("2", "Rewards", "Food:Groceries", -1000),
            t("3", "Rewards", "Bills:Internet", -2000),
            t("4", "rewards", "Transfer", 2500),
            t("5", "Chequing", "Transfer", -2500),
        ])
        .unwrap();
        let accounts = db.accounts().unwrap();
        let rewards = accounts.iter().find(|a| a.name == "Rewards").unwrap();
        assert_eq!((rewards.tx_count, rewards.balance_cents), (4, -500), "\"rewards\" is the same account");
        assert_eq!(accounts.len(), 2);

        let refused = db.set_account_archived(rewards.id, true).unwrap_err().to_string();
        assert!(refused.contains("−$5.00"), "{refused}");
        assert!(!db.accounts().unwrap()[0].archived);
        db.replace_source("s2", &[NewTx { source: "s2".into(), ..t("7", "Rewards", "Transfer", 500) }]).unwrap();
        db.set_account_archived(rewards.id, true).unwrap();
        db.replace_source("s2", &[]).unwrap();
        db.replace_source("s", &[t("6", "REWARDS", "Food:Groceries", -100)]).unwrap();
        let rewards = db.accounts().unwrap().into_iter().find(|a| a.id == rewards.id).unwrap();
        assert!(rewards.archived, "a re-import keeps the archive flag");
        assert_eq!((rewards.balance_cents, rewards.last_date.as_deref()), (-100, Some("2025-01-01")));
    }

    #[test]
    fn version_1_databases_migrate_to_account_ids() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA_V1).unwrap();
        conn.execute_batch(
            "PRAGMA user_version = 1;
             INSERT INTO categories (id, name) VALUES (7, 'Food:Groceries');
             INSERT INTO transactions VALUES ('a', 's', 'Visa', '2024-01-02', 'Shop', 7, '', -1234);
             INSERT INTO transactions VALUES ('b', 's', 'Chequing', '2024-01-03', 'Pay', NULL, '', 50000);
             INSERT INTO transactions VALUES ('c', 's', 'Visa', '2024-01-04', 'Shop', 7, 'x', -66);",
        )
        .unwrap();
        let db = Db::init(conn).unwrap();
        let version: i32 = db.conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        let txs = db.all_transactions().unwrap();
        assert_eq!(txs.len(), 3);
        assert_eq!(txs.iter().find(|t| t.id == "c").unwrap().account, "Visa");
        assert_eq!(txs.iter().find(|t| t.id == "a").unwrap().category, "Food:Groceries");
        let names: Vec<(String, i64)> = db.accounts().unwrap().into_iter().map(|a| (a.name, a.balance_cents)).collect();
        assert_eq!(names, [("Chequing".to_string(), 50000), ("Visa".to_string(), -1300)]);
    }

    #[test]
    fn merged_accounts_keep_old_names_for_imports() {
        let mut db = Db::open_in_memory().unwrap();
        let t = |id: &str, source: &str, account: &str, cents: i64| NewTx {
            source: source.into(), account: account.into(), amount_cents: cents, ..tx(id, "2023-05-01", "Food:Groceries")
        };
        db.replace_source("ynab", &[t("1", "ynab", "Rewards Card Gold", -100), t("2", "ynab", "Rewards Card Gold", -50)]).unwrap();
        db.replace_source("sheet", &[t("3", "sheet", "Rewards Card", -25)]).unwrap();
        assert!(db.merge_account("Rewards Card Gold", "Rewards Card").unwrap());
        assert!(!db.merge_account("Rewards Card Gold", "Rewards Card").unwrap(), "repeating is a no-op");
        let accounts = db.accounts().unwrap();
        assert_eq!(accounts.iter().map(|a| (a.name.as_str(), a.balance_cents)).collect::<Vec<_>>(), [("Rewards Card", -175)]);
        // A re-import under the old name lands in the merged account.
        db.replace_source("ynab", &[t("1", "ynab", "rewards card gold", -100)]).unwrap();
        let accounts = db.accounts().unwrap();
        assert_eq!((accounts.len(), accounts[0].balance_cents), (1, -125));
        assert_eq!(db.account_aliases(accounts[0].id).unwrap(), ["Rewards Card Gold"]);
        // Renaming onto an existing account asks first.
        let other = db.replace_source("x", &[t("4", "x", "Maple Chequing", 10)]).unwrap();
        assert_eq!(other.inserted, 1);
        let td = db.accounts().unwrap().into_iter().find(|a| a.name == "Maple Chequing").unwrap();
        assert!(matches!(db.rename_account(td.id, "rewards card", false).unwrap(), Rename::WouldMerge { moving: 1, .. }));
    }

    #[test]
    fn overrides_touch_exactly_one_row() {
        let mut db = Db::open_in_memory().unwrap();
        let t = |id: &str, payee: &str, cents: i64| NewTx { account: "Chequing".into(), payee: payee.into(), amount_cents: cents, ..tx(id, "2023-04-03", "Income") };
        db.replace_source("sheet", &[t("1", "ACTIVE", 1_234_567), t("2", "TSFR TO A/C", -2_000_000), t("3", "ACTIVE", 456_789)]).unwrap();
        let o = |payee: Option<&str>, cents: i64, action: OverrideAction| Override {
            source: None, account: "Chequing".into(), date: "2023-04-03".into(), amount_cents: cents,
            payee_contains: payee.map(String::from), action, memo: Some("share sale".into()),
        };
        let set = |c: &str| OverrideAction::Set { category: Some(c.into()), payee: None, amount_cents: None };
        db.apply_override(&o(Some("active"), 1_234_567, set("Equity:Shares sold"))).unwrap();
        db.apply_override(&o(Some("active"), 1_234_567, set("Equity:Shares sold"))).unwrap();
        let row = db.all_transactions().unwrap().into_iter().find(|r| r.id == "1").unwrap();
        assert_eq!((row.category.as_str(), row.memo.as_str()), ("Equity:Shares sold", "share sale"), "repeating does not repeat the note");
        assert!(db.apply_override(&o(None, 999, set("X"))).is_err(), "no match is an error");
        db.apply_override(&o(Some("TSFR"), -2_000_000, OverrideAction::Exclude)).unwrap();
        assert_eq!(db.all_transactions().unwrap().len(), 2);
        assert!(is_non_budget("Equity:Shares sold") && is_non_budget("Transfer") && !is_non_budget("Income"));
    }

    #[test]
    fn files_are_stored_once_and_kept_when_taken_off() {
        let db = Db::open_in_memory().unwrap();
        let dir = std::env::temp_dir().join(format!("ledgerly-att-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (store, inbox) = (dir.join("store"), dir.join("inbox"));
        std::fs::create_dir_all(&inbox).unwrap();
        let receipt = inbox.join("Receipt Costco.PDF");
        std::fs::write(&receipt, b"%PDF-1.4 fake receipt").unwrap();

        let a = db.add_attachment(&store, "tx1", &receipt).unwrap();
        assert_eq!((a.name.as_str(), a.bytes, a.tx_ids.clone()), ("Receipt Costco.PDF", 21, vec!["tx1".to_string()]));
        assert!(a.file.ends_with(".pdf") && store.join(&a.file).is_file());
        assert_eq!(db.add_attachment(&store, "tx1", &receipt).unwrap(), a, "same file twice is one attachment");
        let b = db.add_attachment(&store, "tx2", &receipt).unwrap();
        assert_eq!((b.id, b.tx_ids.len()), (a.id, 2), "one file on both transactions");
        assert_eq!(db.attachment_counts().unwrap().get("tx1"), Some(&1));

        db.unlink_attachment(a.id, "tx1").unwrap();
        assert!(db.unlink_attachment(a.id, "tx1").is_err(), "already off");
        let kept = db.unlink_attachment(a.id, "tx2").unwrap();
        assert!(kept.tx_ids.is_empty() && store.join(&kept.file).is_file(), "kept, unattached");
        assert!(db.attachments("tx1").unwrap().is_empty());
        assert_eq!(db.all_attachments().unwrap(), std::slice::from_ref(&kept));
        assert!(db.link_attachment(a.id, "tx3").unwrap());
        assert!(!db.link_attachment(a.id, "tx3").unwrap(), "already on it");
        assert!(db.link_attachment(999, "tx3").is_err());

        // Stored without a transaction, then attached; deleting takes it off everything.
        let note = inbox.join("note.txt");
        std::fs::write(&note, "trade confirmation").unwrap();
        let n = db.store_file(&store, &note).unwrap();
        assert!(n.tx_ids.is_empty() && n.id != a.id);
        assert_eq!(db.store_file(&store, &note).unwrap().id, n.id);
        db.link_attachment(n.id, "tx3").unwrap();
        assert_eq!(db.attachments("tx3").unwrap().iter().map(|f| f.id).collect::<Vec<_>>(), [a.id, n.id]);
        db.delete_attachment(&store, n.id).unwrap();
        assert!(!store.join(&n.file).exists() && db.attachment(n.id).unwrap().is_none());
        assert_eq!(db.attachments("tx3").unwrap().len(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn version_20_attachments_become_files_and_links() {
        let mut db = Db::open_in_memory().unwrap();
        db.conn
            .execute_batch(
                "DROP TABLE attachments; DROP TABLE files; DROP TABLE tx_links;
                 CREATE TABLE attachments (id INTEGER PRIMARY KEY, tx_id TEXT NOT NULL, file TEXT NOT NULL, name TEXT NOT NULL,
                     bytes INTEGER NOT NULL, sha256 TEXT NOT NULL, added TEXT NOT NULL, UNIQUE (tx_id, sha256));
                 INSERT INTO attachments VALUES (4, 'a', 'aa/aa.pdf', 'bill.pdf', 10, 'aa', '2026-01-01T00:00:00-05:00');
                 INSERT INTO attachments VALUES (7, 'b', 'aa/aa.pdf', 'bill.pdf', 10, 'aa', '2026-01-02T00:00:00-05:00');
                 INSERT INTO attachments VALUES (9, 'b', 'bb/bb.jpg', 'photo.jpg', 20, 'bb', '2026-01-03T00:00:00-05:00');
                 PRAGMA user_version = 20;",
            )
            .unwrap();
        let conn = std::mem::replace(&mut db.conn, Connection::open_in_memory().unwrap());
        let db = Db::init(conn).unwrap();
        let all = db.all_attachments().unwrap();
        assert_eq!(all.iter().map(|a| (a.name.as_str(), a.tx_ids.join(","))).collect::<Vec<_>>(), [("bill.pdf", "a,b".to_string()), ("photo.jpg", "b".to_string())]);
        assert_eq!(all[0].added, "2026-01-01T00:00:00-05:00");
        assert_eq!(db.attachments("b").unwrap().iter().map(|a| a.file.as_str()).collect::<Vec<_>>(), ["aa/aa.pdf", "bb/bb.jpg"]);
        let link_ids: Vec<i64> = db.conn.prepare("SELECT id FROM attachments ORDER BY id").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        assert_eq!(link_ids, [4, 7, 9]);
    }

    #[test]
    fn delete_category_leaves_its_transactions_uncategorised() {
        let mut db = Db::open_in_memory().unwrap();
        db.replace_source("t", &[tx("a", "2026-01-01", "Food:Snacks"), tx("b", "2026-01-02", "Food:Groceries")]).unwrap();
        let snacks = db.categories().unwrap().into_iter().find(|c| c.name == "Food:Snacks").unwrap().id;
        assert_eq!(db.delete_category(snacks).unwrap(), 1);
        let txs = db.all_transactions().unwrap();
        assert_eq!(txs.iter().find(|t| t.id == "a").unwrap().category, "", "uncategorised now");
        assert!(db.categories().unwrap().iter().all(|c| c.name != "Food:Snacks"));
        let transfer = db.categories().unwrap().into_iter().find(|c| c.name == TRANSFER).unwrap().id;
        assert!(db.delete_category(transfer).is_err(), "built in");
    }

    #[test]
    fn deleting_a_transaction_keeps_its_files() {
        let mut db = Db::open_in_memory().unwrap();
        db.replace_source("t", &[tx("a", "2026-01-01", "Food"), tx("b", "2026-01-02", "Food")]).unwrap();
        let dir = std::env::temp_dir().join(format!("ledgerly-delete-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("receipt.txt");
        std::fs::write(&file, "x").unwrap();
        db.add_attachment(&dir.join("store"), "b", &file).unwrap();
        assert_eq!(db.delete_transaction("a").unwrap(), 0);
        assert_eq!(db.delete_transaction("b").unwrap(), 1);
        assert!(db.delete_transaction("a").is_err(), "already gone");
        assert!(db.all_transactions().unwrap().is_empty());
        let kept = db.all_attachments().unwrap();
        assert!(kept.len() == 1 && kept[0].tx_ids.is_empty(), "the file stays, unattached");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn transfer_is_built_in() {
        let mut db = Db::open_in_memory().unwrap();
        let t = cat(&db, TRANSFER);
        assert!(t.built_in && !t.archived, "present and active in a new database");
        let food = db.add_category("Food:Groceries").unwrap();
        assert!(db.set_archived(t.id, true).is_err());
        assert!(db.rename_category(t.id, "Moves", false).is_err());
        assert!(db.rename_category(food, "transfer", true).is_err(), "nothing merges into Transfer");
        assert!(db.add_category("TRANSFER").is_err());
        assert!(!cat(&db, "Food:Groceries").built_in);

        // A Transfer archived by an older build comes back on open.
        db.conn.execute("UPDATE categories SET archived = 1 WHERE id = ?1", params![t.id]).unwrap();
        let reopened = Db::init(std::mem::replace(&mut db.conn, Connection::open_in_memory().unwrap())).unwrap();
        assert!(!cat(&reopened, TRANSFER).archived);
    }

    #[test]
    fn income_is_kept_but_stays_in_the_budget() {
        let mut db = Db::open_in_memory().unwrap();
        let income = cat(&db, INCOME);
        assert!(income.protected && !income.built_in && !income.archived, "a new database has Income, in the budget");
        assert!(!is_non_budget(INCOME));
        assert!(db.set_archived(income.id, true).is_err());
        assert!(db.rename_category(income.id, "Salary", false).is_err());
        assert!(db.delete_category(income.id).is_err());
        // Others go under it, and a category can still be merged into it.
        let salary = db.add_category("Income:Salary").unwrap();
        assert!(db.delete_category(salary).is_ok());
        let pay = db.add_category("Pay").unwrap();
        assert!(db.rename_category(pay, "income", true).is_ok());
        // Always money in, whatever kind was stored for it.
        assert_eq!(crate::budget::kind_of(INCOME, "fixed"), crate::budget::Kind::Income);
    }

    #[test]
    fn starting_balance_is_built_in_and_takes_opening_rows() {
        let mut db = Db::open_in_memory().unwrap();
        let s = cat(&db, STARTING_BALANCE);
        assert!(s.built_in && !s.archived && is_non_budget(STARTING_BALANCE));
        assert!(db.set_archived(s.id, true).is_err());
        let row = |id: &str, payee: &str, category: &str| NewTx {
            id: id.into(),
            source: "ynab".into(),
            account: "Maple Savings".into(),
            date: "2012-11-05".into(),
            payee: payee.into(),
            category: category.into(),
            memo: String::new(),
            amount_cents: 250_000,
            external_id: String::new(),
        };
        db.replace_source("ynab", &[row("a", "Starting Balance", "Pre-YNAB Debt:Maple Savings"), row("b", "Interest", "Saving:Interest")]).unwrap();
        let txs = db.all_transactions().unwrap();
        assert_eq!(txs.iter().find(|t| t.id == "a").unwrap().category, STARTING_BALANCE);
        assert_eq!(txs.iter().find(|t| t.id == "b").unwrap().category, "Saving:Interest");
    }

    #[test]
    fn rename_keeps_history_and_old_name_as_alias() {
        let mut db = loaded();
        let id = cat(&db, "Insurance:Life Insurance").id;
        assert_eq!(db.rename_category(id, "Insurance:Term Life", false).unwrap(), Rename::Done);
        assert_eq!(db.all_transactions().unwrap().iter().find(|t| t.id == "1").unwrap().category, "Insurance:Term Life");
        assert_eq!(db.category_aliases(id).unwrap(), vec!["Insurance:Life Insurance"]);

        // A re-import that still uses the old name lands in the renamed category.
        db.replace_source("s", &[tx("1", "2024-01-01", "Insurance:Life Insurance")]).unwrap();
        assert_eq!(cat(&db, "Insurance:Term Life").tx_count, 1);
        assert!(db.categories().unwrap().iter().all(|c| c.name != "Insurance:Life Insurance"));
    }

    #[test]
    fn case_only_rename_needs_no_alias() {
        let mut db = loaded();
        let id = cat(&db, "Bills:Life Insurance").id;
        db.rename_category(id, "bills:life insurance", false).unwrap();
        assert_eq!(cat(&db, "bills:life insurance").id, id);
        assert!(db.category_aliases(id).unwrap().is_empty());
    }

    #[test]
    fn rename_onto_existing_asks_then_merges() {
        let mut db = loaded();
        let from = cat(&db, "Insurance:Life Insurance").id;
        let into = cat(&db, "Bills:Life Insurance").id;
        let answer = db.rename_category(from, "bills:life insurance", false).unwrap();
        assert_eq!(answer, Rename::WouldMerge { into_id: into, into_name: "Bills:Life Insurance".into(), moving: 1 });
        assert_eq!(cat(&db, "Insurance:Life Insurance").tx_count, 1, "nothing changes until confirmed");

        db.rename_category(from, "bills:life insurance", true).unwrap();
        assert_eq!(cat(&db, "Bills:Life Insurance").tx_count, 3);
        assert!(db.categories().unwrap().iter().all(|c| c.id != from));
        assert_eq!(db.category_aliases(into).unwrap(), vec!["Insurance:Life Insurance"]);
    }

    #[test]
    fn merge_carries_aliases_along() {
        let mut db = loaded();
        let a = cat(&db, "Insurance:Life Insurance").id;
        db.rename_category(a, "Insurance:Old", false).unwrap();
        db.rename_category(a, "Bills:Life Insurance", true).unwrap();
        let into = cat(&db, "Bills:Life Insurance").id;
        assert_eq!(db.category_aliases(into).unwrap(), vec!["Insurance:Life Insurance", "Insurance:Old"]);
    }

    #[test]
    fn renaming_to_an_alias_takes_the_name_back() {
        let mut db = loaded();
        let id = cat(&db, "Insurance:Life Insurance").id;
        db.rename_category(id, "Insurance:Temp", false).unwrap();
        db.rename_category(id, "Insurance:Life Insurance", false).unwrap();
        assert_eq!(db.category_aliases(id).unwrap(), vec!["Insurance:Temp"]);
    }

    #[test]
    fn add_rejects_duplicates_and_old_names() {
        let mut db = loaded();
        assert!(db.add_category("bills:LIFE insurance").is_err());
        assert!(db.add_category("   ").is_err());
        let id = cat(&db, "Insurance:Life Insurance").id;
        db.rename_category(id, "Insurance:Term Life", false).unwrap();
        let err = db.add_category("Insurance:Life Insurance").unwrap_err().to_string();
        assert!(err.contains("old name"), "{err}");
        let new = db.add_category("  Housing:Parking  ").unwrap();
        assert_eq!(cat(&db, "Housing:Parking").id, new);
        assert_eq!(cat(&db, "Housing:Parking").tx_count, 0);
    }

    #[test]
    fn archived_categories_cannot_be_assigned() {
        let db = loaded();
        let c = cat(&db, "Bills:Life Insurance");
        db.set_archived(c.id, true).unwrap();
        assert!(cat(&db, "Bills:Life Insurance").archived);
        assert!(db.set_transaction_category("4", c.id).is_err());
        db.set_archived(c.id, false).unwrap();
        db.set_transaction_category("4", c.id).unwrap();
        assert_eq!(cat(&db, "Bills:Life Insurance").tx_count, 3);
    }

    #[test]
    fn bank_ids_keep_imports_from_doubling() {
        let mut db = Db::open_in_memory().unwrap();
        let t = |id: &str, source: &str, ext: &str, cents: i64| NewTx {
            source: source.into(), account: "Chequing".into(), amount_cents: cents, external_id: ext.into(), ..tx(id, "2026-11-02", "")
        };
        db.replace_source("sheet", &[t("s1", "sheet", "104", -100), t("s2", "sheet", "", -50)]).unwrap();
        // A file brings the Sheet's row again, plus a new one: only the new one goes in.
        assert_eq!(db.import_new(&[t("ofx:1", "ofx", "104", -100), t("ofx:2", "ofx", "105", -7)]).unwrap(), 1);
        assert_eq!(db.import_new(&[t("ofx:2", "ofx", "105", -7)]).unwrap(), 0, "the same file twice");
        assert_eq!(db.external_ids("chequing").unwrap().len(), 2);
        // A later Sheet dump that also has row 105 keeps the imported one.
        let stats = db.replace_source("sheet", &[t("s1", "sheet", "104", -100), t("s3", "sheet", "105", -7)]).unwrap();
        assert_eq!((stats.inserted, stats.skipped), (1, 1));
        assert_eq!(db.all_transactions().unwrap().len(), 2);

        assert_eq!(db.account_link("30800 1").unwrap(), None);
        db.set_account_link("30800 1", "chequing").unwrap();
        assert_eq!(db.account_link("30800 1").unwrap().as_deref(), Some("Chequing"));
    }

    #[test]
    fn copy_includes_everything() {
        let db = loaded();
        let dir = std::env::temp_dir().join(format!("ledgerly-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("copy.db");
        db.copy_to(&path).unwrap();
        let copy = Db::open(&path).unwrap();
        assert_eq!(copy.all_transactions().unwrap().len(), 5);
        // Windows cannot delete a file that is still open.
        drop(copy);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
