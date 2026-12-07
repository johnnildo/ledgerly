# Ledgerly design

How the pieces fit, and the rules the code keeps.

## Principles

- **Local first.** One SQLite file holds everything; nothing leaves the machine except calls to
  Splitwise when you connect it. Secrets (the Splitwise key) stay in the desktop keyring.
- **Money is integer cents** (`i64`), never floating point.
- **Your edits win.** Imports never overwrite a date, description or category you changed;
  they only add rows, correct amounts the source changed, and remove rows the source deleted.
- **Locations follow XDG**: data in `$XDG_DATA_HOME/ledgerly`, settings in
  `$XDG_CONFIG_HOME/ledgerly`, cache in `$XDG_CACHE_HOME/ledgerly`, resolved with the
  `directories` crate. The log is in `$XDG_STATE_HOME/ledgerly` (each system's own log folder
  on macOS and Windows).
- **Adding and changing things works the same on every page.** One primary "New …" button at
  the top right of the page; clicking a row edits it. New and Edit share one dialog
  (`ui/form-dialog.slint`): the fields, Delete… on the left when there is something to delete,
  Cancel and Add (new) or Save (edit) on the right. Enter in a field adds or saves, Esc and ×
  close. What is wrong shows inside the dialog; a delete or merge is confirmed there, with a
  red button; when it is done the dialog closes and a toast says what changed.

## Workspace

| Crate | What it holds |
|---|---|
| `ledgerly-core` | The model, the database and its migrations, importers, budget, cash flow, transfers, reports. No UI. |
| `ledgerly-cli` | `ledgerly`: bulk loads and checks (reload from YNAB or spreadsheet exports, bank-file checks, budget files). |
| `ledgerly-app` | `ledgerly-app`: the Slint window. `controller.rs` handles every UI event; the `.slint` files never touch the database. |

The UI uses its own design tokens (`ui/theme.slint`, light and dark, following the desktop's
scheme), reusable widgets (`ui/widgets.slint`) and the bundled Inter font.

## Data model

- **Accounts**: bank accounts, cards, lines of credit, investments, and shared accounts (a
  Splitwise group). Each has a net-worth group (liquid, investments, education savings) and can
  be left out of net worth or archived once at $0.00.
- **Categories** are `Group:Name`. Three are built in: `Transfer` (money between your own
  accounts), `Starting Balance` (an account's opening balance) and `Split` (the parent row of a
  split transaction; its lines carry the categories). Renaming onto an existing name merges,
  keeping the old name as an alias so imports still land.
- **Transactions** have an `external_id` (the bank's FITID or the Splitwise id) so imports are
  idempotent, a `transfer_id` linking the two sides of a transfer, and a `split_of` on each part
  of a split pointing at the transaction it splits.
- **Budget**: plans per category and month, notes per category or month, and a kind per
  category (income, fixed, variable, left out). Nothing resets at month end. A category's
  budget for a year (`year_plans`) is typed once and stays put; its monthly plans are the
  projection, and the year's forecast is what happened so far plus the plans ahead. Typed for a
  year whose months are empty, it is spread over them in whole dollars (Plan all of a year sets
  it from the months it fills). A yearly category (`categories.yearly`: repairs, travel, gifts)
  has plans only in the months it is expected in, and its forecast never drops below its budget
  until the year is over; an expected month that passed with nothing spent is flagged.
- **Labels** (`labels`, `tx_labels`): names put on transactions by hand to group them by trip
  or event across categories; a transaction can carry several, and a label on a split covers its
  parts. Linked by transaction id without a foreign key, like attachments, so re-importing keeps
  them. A label's total leaves out transfers, split parents and equity. A label whose rows all
  carry another is shown inside it. Labels picked in `budget.exclude_labels` (Settings table)
  are left out of the budget's actuals, so years compare without one-off events.
- **Bills**: recurring amounts on an account. A bill can be fixed, a settle-up (estimated from a
  shared account's balance, its own bills and the usual spending in shared categories), or a
  card statement (estimated from the open cycle's charges and the card's usual spending).
- **Settings** and **Splitwise groups** (which group goes to which account).

Migrations are numbered SQL steps in `db.rs`, applied in order from `PRAGMA user_version`.

## Rules worth knowing

- **Bank imports** skip rows whose FITID the account already has. A row typed by hand (no
  import id) with the same amount within 7 days is taken over instead of duplicated.
- **Splitwise imports** compare by Splitwise id. Only a new amount counts as a change; deleted
  expenses are removed. A split created from Ledgerly is dated the day it is added.
- **Whose books** (Settings): a household can share one Splitwise key, each with their own
  Ledgerly. The setting picks the group member the books belong to (the key's owner by default):
  imports show that member's side and splits are recorded as paid by them. A group they are not
  in is refused rather than imported with wrong amounts.
- **Typed transactions** ("New transaction") start uncategorised; a later import of the same
  amount takes them over, as above.
- **Splits**: "Split by category…" keeps the row as the parent (category `Split`, left out of
  totals) and adds one part per category in the same account. Parts are never taken over by an
  import and follow the parent's date and text; giving the parent one category, filing it as a
  transfer or a new Splitwise amount takes the split apart. Splits from the old Sheet import have
  unlinked parts and stay as they are.
- **Dropping files** on the window imports bank files and Splitwise exports (or attaches them while
  a transaction's attachments are open). winit reports drops on X11, Windows and macOS; on
  Wayland `dropped.rs` listens on the seat's data device itself.
- **Splitwise CSV exports** (a group's "Export as spreadsheet") have no ids: each line is matched
  to the account by amount, the same day first, then within a week, then within 45 days when the
  description shares a word. Unmatched lines are added only from the last matched line on (older
  history was usually recorded another way), and the file's total balance is checked like a
  bank balance. The account is the group's, or the one picked once for that group's files.
- **Transfers**: picking "Transfer…" then an account offers that account's possible other sides
  (the exact opposite amount within 30 days, then near misses for cents and fees). Existing
  transfers are paired once after the upgrade that added links.

## Checks

- `cargo test` for the core and the app's models.
- `ledgerly-app --screenshots <folder>` renders the app with Slint's software renderer, drives
  every page on the demo household (`crates/ledgerly-app/src/demo.rs`) in a temporary folder,
  asserts on the results and writes screenshots. It needs no display and no data of yours.
- `ledgerly-app --demo-shots <folder>` saves the screenshots used in the README.
