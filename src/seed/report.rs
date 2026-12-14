//! The short "layers" block seed commands end with: what is seeding, then the one command that fills a
//! layer still missing.

pub fn layer_block(rows: &[(&str, String)], next: Option<String>) {
    let mut rows: Vec<(&str, String)> = rows.to_vec();
    if let Some(n) = next {
        rows.push(("next", n));
    }
    let Some(width) = rows.iter().map(|(l, _)| l.len()).max() else {
        return;
    };
    println!();
    for (label, value) in rows {
        println!("    {label:<width$}  {value}");
    }
}

/// At most 20 names, then a count of the rest.
pub fn print_capped(lines: &[String]) {
    for l in lines.iter().take(20) {
        println!("      {l}");
    }
    if lines.len() > 20 {
        println!("      ... and {} more", lines.len() - 20);
    }
}
