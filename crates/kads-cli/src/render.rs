//! Plain-text tables for the CLI output.

/// Left-aligned columns, two spaces apart, trailing spaces trimmed.
pub fn table<S: AsRef<str>>(headers: &[&str], rows: &[Vec<S>]) -> String {
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            if let Some(w) = widths.get_mut(i) {
                *w = (*w).max(cell.as_ref().chars().count());
            }
        }
    }
    let mut out = String::new();
    let header_cells: Vec<&str> = headers.to_vec();
    out.push_str(&line(&header_cells, &widths));
    out.push('\n');
    for row in rows {
        out.push_str(&line(row, &widths));
        out.push('\n');
    }
    out
}

fn line<S: AsRef<str>>(cells: &[S], widths: &[usize]) -> String {
    let mut parts = Vec::with_capacity(cells.len());
    for (i, cell) in cells.iter().enumerate() {
        let w = widths.get(i).copied().unwrap_or(0);
        parts.push(format!("{:<w$}", cell.as_ref(), w = w));
    }
    parts.join("  ").trim_end().to_string()
}
