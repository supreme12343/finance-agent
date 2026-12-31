//! Finance Agent: CSV expense/portfolio analyser.
//! Deterministic statistics + rule-based suggestions, offline, std-only.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::env;
use std::fs;
use std::process::ExitCode;

#[derive(Debug, Clone, PartialEq)]
struct Txn<'a> {
    date: Cow<'a, str>,
    description: Cow<'a, str>,
    category: Cow<'a, str>,
    /// Positive = money out (expense); negative = money in (income/refund).
    amount: f64,
}

/// Minimal CSV field splitter supporting double-quoted fields with commas.
fn split_csv_line<'a>(line: &'a str) -> Vec<Cow<'a, str>> {
    // Fast path (common case): no quotes, one allocation per field.
    if !line.contains('"') {
        // Borrowed slices: zero allocation per field on the common path.
        return line.split(',').map(|f| Cow::Borrowed(f.trim())).collect();
    }
    let mut fields = Vec::with_capacity(line.bytes().filter(|&b| b == b',').count() + 1);
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if in_quotes && chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            '"' => in_quotes = !in_quotes,
            ',' if !in_quotes => {
                fields.push(Cow::Owned(trim_owned(std::mem::take(&mut cur))));
            }
            _ => cur.push(c),
        }
    }
    fields.push(Cow::Owned(trim_owned(cur)));
    fields
}

/// Trim in place instead of allocating a second String via trim().to_string().
fn trim_owned(mut s: String) -> String {
    let start = s.len() - s.trim_start().len();
    let end = s.trim_end().len();
    if start >= end { s.clear(); return s; }
    s.drain(..start);
    s.truncate(end - start);
    s
}

/// Parse CSV with header `date,description,category,amount`
/// (column order is detected from the header; amount may have $/commas).
fn parse_csv<'a>(text: &'a str) -> Result<Vec<Txn<'a>>, String> {
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let header = lines.next().ok_or("empty CSV")?;
    let cols: Vec<String> = split_csv_line(header)
        .iter()
        .map(|c| c.to_lowercase())
        .collect();
    let idx = |name: &str, fallback: usize| {
        cols.iter().position(|c| c.contains(name)).unwrap_or(fallback)
    };
    let (di, de, ca, am) = (idx("date", 0), idx("desc", 1), idx("categ", 2), idx("amount", 3));

    let mut txns = Vec::with_capacity(text.len() / 32);
    for (n, line) in lines.enumerate() {
        let mut f = split_csv_line(line);
        // Parse the amount from the borrowed field: only allocate when
        // currency symbols / thousands commas actually need stripping
        // (previously two replace() allocations plus a clone per row).
        let raw = f.get(am).map(|s| &**s).unwrap_or("");
        let amount: f64 = if raw.contains(['$', '£', '€', ',']) {
            let cleaned: String = raw.chars()
                .filter(|c| !matches!(c, '$' | '£' | '€' | ',')).collect();
            cleaned.trim().parse()
        } else {
            raw.trim().parse()
        }
        .map_err(|_| format!("line {}: bad amount '{}'", n + 2, raw))?;
        // Move fields out instead of cloning each one.
        let mut take = |i: usize| {
            if i < f.len() { std::mem::take(&mut f[i]) } else { Cow::Borrowed("") }
        };
        let category = take(ca);
        txns.push(Txn {
            date: take(di),
            description: take(de),
            category: if category.is_empty() { Cow::Borrowed("Uncategorised") } else { category },
            amount,
        });
    }
    if txns.is_empty() {
        return Err("CSV has a header but no transactions".into());
    }
    Ok(txns)
}

fn totals_by_category(txns: &[Txn<'_>]) -> BTreeMap<String, f64> {
    let mut map = BTreeMap::new();
    for t in txns.iter().filter(|t| t.amount > 0.0) {
        // Clone the category only the first time it is seen, not per row.
        if let Some(v) = map.get_mut(&*t.category) {
            *v += t.amount;
        } else {
            map.insert(t.category.clone().into_owned(), t.amount);
        }
    }
    map
}

/// Mean/std of expense amounts, iterated in place (no Vec<f64> copy).
/// `sum`/`count` come from the caller's pass over the same rows in the
/// same order, so results are identical to summing a collected Vec.
fn expense_std(txns: &[Txn<'_>], sum: f64, count: usize) -> (f64, f64) {
    if count == 0 {
        return (0.0, 0.0);
    }
    let mean = sum / count as f64;
    let var = txns.iter().filter(|t| t.amount > 0.0)
        .map(|t| (t.amount - mean).powi(2)).sum::<f64>() / count as f64;
    (mean, var.sqrt())
}

#[cfg(test)]
fn expense_sum_count(txns: &[Txn<'_>]) -> (f64, usize) {
    txns.iter().filter(|t| t.amount > 0.0)
        .fold((0.0, 0), |(s, n), t| (s + t.amount, n + 1))
}

#[derive(Debug)]
struct Anomaly<'a> {
    txn: Txn<'a>,
    reason: String,
}

/// Flag: (a) amount > mean + 2*std of expenses, (b) > 3x its category
/// average, (c) exact duplicate date+description+amount.
#[cfg(test)]
fn anomalies<'a>(txns: &[Txn<'a>]) -> Vec<Anomaly<'a>> {
    let (sum, count) = expense_sum_count(txns);
    let (mean, std) = expense_std(txns, sum, count);
    anomalies_with(txns, mean, std)
}

fn anomalies_with<'a>(txns: &[Txn<'a>], mean: f64, std: f64) -> Vec<Anomaly<'a>> {

    let mut cat_sum: BTreeMap<&str, (f64, usize)> = BTreeMap::new();
    for t in txns.iter().filter(|t| t.amount > 0.0) {
        let e = cat_sum.entry(&*t.category).or_insert((0.0, 0));
        e.0 += t.amount;
        e.1 += 1;
    }

    let mut out = Vec::new();
    // Borrowed date + Cow description (owned only when it actually has
    // uppercase to fold) in a HashMap: no per-row String clones or
    // BTree string comparisons. Lookup-only, so output order is unchanged.
    let mut seen: HashMap<(&str, Cow<'_, str>, i64), usize> =
        HashMap::with_capacity(txns.len());
    for t in txns {
        let desc: Cow<'_, str> = if t.description.chars().any(|c| c.is_uppercase()) {
            Cow::Owned(t.description.to_lowercase())
        } else {
            Cow::Borrowed(&*t.description)
        };
        let key = (&*t.date, desc, (t.amount * 100.0) as i64);
        let count = {
            let c = seen.entry(key).or_insert(0);
            *c += 1;
            *c
        };
        if count > 1 {
            out.push(Anomaly {
                txn: t.clone(),
                reason: "exact duplicate of an earlier transaction".into(),
            });
            continue;
        }
        if t.amount <= 0.0 {
            continue;
        }
        if std > 0.0 && t.amount > mean + 2.0 * std {
            out.push(Anomaly {
                txn: t.clone(),
                reason: format!(
                    "amount {:.2} is > mean+2σ ({:.2}) of all expenses",
                    t.amount,
                    mean + 2.0 * std
                ),
            });
        } else if let Some((sum, n)) = cat_sum.get(&*t.category) {
            let avg = sum / *n as f64;
            if *n >= 3 && t.amount > 3.0 * avg {
                out.push(Anomaly {
                    txn: t.clone(),
                    reason: format!(
                        "amount {:.2} is > 3x the {} average ({:.2})",
                        t.amount, t.category, avg
                    ),
                });
            }
        }
    }
    out
}

/// Rule-based savings suggestions from category shares.
fn suggestions(ranked: &[(&String, &f64)], total_spend: f64, income: f64) -> Vec<String> {
    let mut out = Vec::new();
    if total_spend <= 0.0 {
        return vec!["No spending recorded; nothing to optimise.".into()];
    }
    for (cat, amt) in ranked {
        let share = *amt / total_spend * 100.0;
        if share > 35.0 {
            out.push(format!(
                "{cat} is {share:.0}% of spend ({amt:.2}); a 10% cut saves {:.2}/period.",
                *amt * 0.10
            ));
        }
    }
    let lower = |s: &str| s.to_lowercase();
    for (cat, amt) in ranked {
        let c = lower(cat);
        if c.contains("subscription") || c.contains("entertainment") {
            out.push(format!(
                "Audit {cat} ({amt:.2}): cancel anything unused in 30 days; typical saving 20-40%."
            ));
        }
        if c.contains("food") || c.contains("dining") || c.contains("restaurant") {
            out.push(format!(
                "{cat} is {amt:.2}; meal-planning / fewer deliveries could save ~{:.2}.",
                *amt * 0.15
            ));
        }
    }
    if income > 0.0 {
        let saved = income - total_spend;
        let rate = saved / income * 100.0;
        if rate < 20.0 {
            out.push(format!(
                "Savings rate is {rate:.0}% of income; 50/30/20 rule suggests aiming for 20% ({:.2}).",
                income * 0.20
            ));
        } else {
            out.push(format!("Savings rate {rate:.0}% — at/above the 20% guideline. Keep it automated."));
        }
    } else {
        out.push("No income rows found (negative amounts); add salary rows for a savings-rate check.".into());
    }
    if out.is_empty() {
        out.push("Spending looks balanced; keep tracking weekly.".into());
    }
    out
}

fn bar(share: f64) -> &'static str {
    let n = (share * 30.0).round() as usize;
    &"##############################"[..n.min(30)]
}

fn render(txns: &[Txn<'_>]) -> String {
    let totals = totals_by_category(txns);
    // One pass for spend/income/biggest/expense sum+count (previously five
    // separate filtered passes plus a collected Vec<f64>); each total still
    // accumulates in row order, and biggest keeps the last maximum on ties,
    // matching Iterator::max_by.
    let (mut total_spend, mut income, mut exp_count) = (-0.0, -0.0, 0usize); // -0.0: matches f64 sum() seed
    let mut biggest: Option<&Txn<'_>> = None;
    for t in txns {
        if t.amount > 0.0 {
            total_spend += t.amount;
            exp_count += 1;
            if biggest.map_or(true, |b| t.amount >= b.amount) { biggest = Some(t); }
        } else if t.amount < 0.0 {
            income += t.amount;
        }
    }
    let income = -income;
    let (mean, std) = expense_std(txns, total_spend, exp_count);

    let mut out = String::with_capacity(2048);
    out.push_str("=== Finance Agent report ===
");
    let _ = writeln!(out, "{} transactions | spend {:.2} | income {:.2} | net {:+.2}",
        txns.len(), total_spend, income, income - total_spend);
    let _ = write!(out, "Expense mean {:.2}, σ {:.2}", mean, std);
    if let Some(b) = biggest {
        let _ = write!(out, " | biggest: {} {:.2} ({})", b.description, b.amount, b.date);
    }
    out.push_str("

Spend by category:
");
    let mut ranked: Vec<(&String, &f64)> = totals.iter().collect();
    ranked.sort_by(|a, b| b.1.partial_cmp(a.1).unwrap());
    for (cat, amt) in &ranked {
        let share = if total_spend > 0.0 { *amt / total_spend } else { 0.0 };
        let _ = writeln!(out, "  {:<16} {:>9.2}  {:>5.1}%  {}",
            cat, amt, share * 100.0, bar(share));
    }

    out.push_str("
Anomalies:
");
    let anoms = anomalies_with(txns, mean, std);
    if anoms.is_empty() {
        out.push_str("  none detected
");
    }
    for a in &anoms {
        let _ = writeln!(out, "  ! {} {} {:.2} [{}] — {}",
            a.txn.date, a.txn.description, a.txn.amount, a.txn.category, a.reason);
    }

    out.push_str("
Savings suggestions:
");
    for s in suggestions(&ranked, total_spend, income) {
        let _ = writeln!(out, "  - {s}");
    }
    out
}

const SAMPLE: &str = "\
date,description,category,amount
2026-12-01,Salary,Income,-2500.00
2026-12-02,Rent,Housing,800.00
2026-12-03,Groceries,Food,120.50
2026-12-04,Metro card,Transport,40.00
2026-12-05,Coffee,Food,6.50
2026-12-06,Streaming,Subscriptions,15.99
2026-12-07,Groceries,Food,98.20
2026-12-08,Restaurant,Food,64.00
2026-12-09,Electricity,Utilities,85.00
2026-12-10,Music app,Subscriptions,10.99
2026-12-11,Taxi,Transport,22.00
2026-12-12,New laptop,Shopping,1450.00
2026-12-13,Groceries,Food,110.00
2026-12-14,Streaming,Subscriptions,15.99
2026-12-14,Streaming,Subscriptions,15.99
2026-12-15,Gym,Health,45.00
";

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let text = match args.first().map(|s| s.as_str()) {
        None => SAMPLE.to_string(),
        Some("-h") | Some("--help") => {
            println!("Usage: finance-agent [expenses.csv]\nCSV header: date,description,category,amount (negative = income). No arg = sample.");
            return ExitCode::SUCCESS;
        }
        Some(path) => match fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("cannot read {path}: {e}");
                return ExitCode::FAILURE;
            }
        },
    };
    match parse_csv(&text) {
        Ok(txns) => {
            print!("{}", render(&txns));
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("parse error: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quoted_fields_and_currency() {
        let txns = parse_csv("date,description,category,amount\n2026-01-01,\"Dinner, fancy\",Food,$64.00\n").unwrap();
        assert_eq!(txns[0].description, "Dinner, fancy");
        assert_eq!(txns[0].amount, 64.0);
    }

    #[test]
    fn totals_and_income_split() {
        let txns = parse_csv(SAMPLE).unwrap();
        let totals = totals_by_category(&txns);
        assert!((totals["Housing"] - 800.0).abs() < 0.01);
        assert!(!totals.contains_key("Income")); // income excluded from spend
    }

    #[test]
    fn flags_duplicate_and_outlier() {
        let txns = parse_csv(SAMPLE).unwrap();
        let anoms = anomalies(&txns);
        assert!(anoms.iter().any(|a| a.reason.contains("duplicate")), "{anoms:?}");
        assert!(anoms.iter().any(|a| a.txn.description == "New laptop"), "{anoms:?}");
    }

    #[test]
    fn bad_amount_is_an_error() {
        assert!(parse_csv("date,description,category,amount\n2026-01-01,X,Food,abc\n").is_err());
    }
}
