# Ledgerly

A personal-finance desktop app: a register of every transaction, a budget that rolls month to
month, bills and cash flow, net worth over time, and imports from your bank's OFX/QFX files and
from Splitwise. Everything stays in one SQLite file on your machine.

Built with heavy help from an AI coding assistant (Claude), under my direction and review.

[![Made with Slint](https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-whitebg.png)](https://slint.dev)

| Budget | Register |
|---|---|
| ![Budget](docs/screenshots/demo-budget.png) | ![Register](docs/screenshots/demo-register.png) |
| **Cashflow** | **Reports** |
| ![Cashflow](docs/screenshots/demo-cashflow.png) | ![Reports](docs/screenshots/demo-reports.png) |
| **Labels** | |
| ![Labels](docs/screenshots/demo-labels.png) | |

The screenshots show a made-up household (`ledgerly-app --demo-shots <folder>` makes them).

## What it does

- **Register**: every transaction from every account, searchable (amounts too), with categories picked as you
  type, attachments (receipts, PDFs, screenshots pasted with Ctrl+V), editing and deleting.
- **Transfers**: the two sides of a transfer between your accounts are linked; pick the account,
  and Ledgerly finds the matching row there or creates it. Click to jump to the other side.
- **Budget**: a budget per category for the year that stays put, with the months as the
  projection, and the year's spending and forecast beside them. Lumpy costs (repairs, travel,
  gifts) get one amount and the months they are expected in. Notes on why a month went over,
  plans filled from averages, from your bills or from last year.
- **Bills and cash flow**: recurring bills, card statements estimated from what is charged so
  far, settle-ups with someone you share costs with, and an account's balance run forward.
- **Reports**: net worth by month, split into liquid money, investments and education savings;
  choose which accounts count.
- **Labels**: put your own labels on transactions ("Coast trip", "Family reunion") to see what a
  trip or an event cost across categories. A transaction can carry several; a label whose rows
  all carry another sits inside it. Put on by hand (pick rows, press L), shown on the Register,
  totalled on Reports → Labels, and can be left out of the budget so years compare without
  one-off events.
- **Links**: tie transactions that belong together (a refund to what it paid back) from a
  right-click, see what they add up to and jump between them.
- **Imports**: OFX/QFX bank files (double-click one to import it; rows you typed by hand are
  matched instead of duplicated), Splitwise groups as accounts (split a transaction with a
  group from a right-click), YNAB 4 budgets and spreadsheet CSV exports.
- **Export**: the transactions the Register shows (one account, a search), copied for pasting into
  a spreadsheet or saved as a CSV file.

## Build and run

Ledgerly is written in Rust with [Slint](https://slint.dev) for the interface. It runs on Linux
(Wayland or X11) and Windows; macOS builds too, and is less tried.

```sh
cargo build --release
./target/release/ledgerly-app
```

Needs Rust 1.85 or newer. It starts no other programs: PDF previews are rendered in-process,
Ctrl+V reads the clipboard itself (files copied in the file manager, or a screenshot), and
attachments open with their default app through the desktop portal (`xdg-desktop-portal`). The
Splitwise key is kept in the desktop keyring (Secret Service: GNOME Keyring, KWallet).

On Windows the Splitwise key goes to the Credential Manager, Ctrl+V pastes files copied in
Explorer or a screenshot, and attachments open with their default app.

To build the Windows version on Linux (with `rustup` and the `mingw-w64-gcc` package):

```sh
rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu
wine target/x86_64-pc-windows-gnu/release/ledgerly-app.exe --screenshots shots   # the check, under Wine
```

`packaging/windows/build-msi.sh` builds the Windows installer, `ledgerly-<version>.msi` (it also
needs `msitools` for `wixl`). It installs for the current user without an administrator prompt,
adds a Start menu shortcut and opens `.ofx`, `.qfx` and `.qbo` files in Ledgerly. To sign the
`.exe` files and the `.msi`, set `LEDGERLY_SIGN_CERT` and `LEDGERLY_SIGN_KEY` to a PEM code-signing
certificate and key (and optionally `LEDGERLY_SIGN_TIMESTAMP` to a timestamp server); signing uses
`osslsigncode`.

On a Mac, `packaging/macos/build-app.sh` builds `Ledgerly.app` and a `.dmg` holding it, universal
for Apple Silicon and Intel Macs (it needs both Rust targets, from `rustup target add
aarch64-apple-darwin x86_64-apple-darwin`). The app opens `.ofx`, `.qfx` and `.qbo` files double-clicked in the Finder. The Splitwise key
goes to the login Keychain.

On Arch Linux, `packaging/arch/PKGBUILD` builds a package from the checkout:

```sh
cd packaging/arch && makepkg -si
```

Data lives in `~/.local/share/ledgerly` (the database and attachments), settings in
`~/.config/ledgerly` and previews in `~/.cache/ledgerly`.

## Installing a release

Each [release](https://github.com/johnnildo/ledgerly/releases) has a Linux archive, a Windows
installer and a macOS disk image, built by GitHub Actions from the tagged commit. They are not
code-signed yet, so the first launch needs one extra step:

- **macOS** (11 or later, Apple Silicon or Intel): open the `.dmg` and drag Ledgerly onto the
  Applications folder beside it, then open it from Applications. The first time it is opened,
  macOS refuses; open System Settings > Privacy & Security and click **Open Anyway** next to
  Ledgerly. Each new download asks once again. If it will not start, the log is in
  `~/Library/Logs/Ledgerly` (Settings > About opens it).
- **Windows**: SmartScreen may say it protected your PC; click **More info**, then **Run anyway**.
- **Linux**: unpack the archive and run `ledgerly-app`.

To check that a file was built by this repository's workflow:
`gh attestation verify <file> --repo johnnildo/ledgerly`.

## Development

- `cargo test` runs the unit tests.
- `ledgerly-app --screenshots <folder>` drives every page without a display, on the demo
  household, checks the results and saves screenshots.
- [docs/DESIGN.md](docs/DESIGN.md) describes how it is put together.

## Licence

MIT, see [LICENSE](LICENSE). Third-party components and their licences are listed in
[THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).
