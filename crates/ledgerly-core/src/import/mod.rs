pub mod corrections;
pub mod ofx;
pub mod sheet_csv;
pub mod splitwise_csv;
pub mod ynab4;
pub mod ynab_csv;

/// Reads a CSV file into memory, dropping a UTF-8 byte-order mark (YNAB writes one).
pub(crate) fn read_csv_text(path: &std::path::Path) -> anyhow::Result<String> {
    use anyhow::Context;
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(text.strip_prefix('\u{feff}').map(str::to_owned).unwrap_or(text))
}
