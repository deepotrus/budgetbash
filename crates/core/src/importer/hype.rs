//! Hype "Lista movimenti" CSV export:
//! `Data operazione,Data contabile,Iban,Tipologia,Nome,Descrizione,Importo ( € )`
//! Dates are dd/mm/yyyy; "Data contabile" is empty while a movement is pending.
//! The IBAN column is ignored.

use std::collections::BTreeMap;
use std::str::FromStr;

use chrono::NaiveDate;
use rust_decimal::Decimal;

use super::BankRow;
use crate::{Error, Result};

const COLUMNS: [&str; 6] = ["Data operazione", "Data contabile", "Tipologia", "Nome", "Descrizione", "Importo"];

pub fn parse(text: &str) -> Result<Vec<BankRow>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut reader = csv::ReaderBuilder::new().has_headers(true).flexible(false).from_reader(text.as_bytes());
    let headers: Vec<String> = reader
        .headers()
        .map_err(|e| Error::Invalid(format!("hype: header: {e}")))?
        .iter()
        .map(|h| h.trim().to_string())
        .collect();
    let mut index = [0usize; 6];
    for (i, column) in COLUMNS.iter().enumerate() {
        index[i] = headers
            .iter()
            .position(|h| h.starts_with(column))
            .ok_or_else(|| Error::Invalid(format!("hype: column {column:?} not found in {headers:?}")))?;
    }

    let mut rows = Vec::new();
    let mut occurrences: BTreeMap<String, usize> = BTreeMap::new();
    for (i, record) in reader.records().enumerate() {
        let line = i + 2;
        let record = record.map_err(|e| Error::Invalid(format!("hype line {line}: {e}")))?;
        let field = |n: usize| record.get(index[n]).unwrap_or("").trim().to_string();
        if record.iter().all(|f| f.trim().is_empty()) {
            continue;
        }
        let date = parse_date(&field(0)).ok_or_else(|| Error::Invalid(format!("hype line {line}: bad date {:?}", field(0))))?;
        let booked_text = field(1);
        let booked = if booked_text.is_empty() {
            None
        } else {
            Some(parse_date(&booked_text).ok_or_else(|| Error::Invalid(format!("hype line {line}: bad date {booked_text:?}")))?)
        };
        let amount = parse_amount(&field(5)).ok_or_else(|| Error::Invalid(format!("hype line {line}: bad amount {:?}", field(5))))?;
        let (kind, name, description) = (field(2), field(3), field(4));

        // Stable key: the booking date is left out (it appears later for pending rows); identical
        // rows on the same day are told apart by their occurrence number.
        let base = format!("hype|{date}|{kind}|{name}|{description}|{}", amount.normalize());
        let n = occurrences.entry(base.clone()).or_insert(0);
        *n += 1;
        rows.push(BankRow { line, date, booked, kind, name, description, amount, key: format!("{base}|{n}") });
    }
    Ok(rows)
}

fn parse_date(text: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(text, "%d/%m/%Y").ok()
}

/// "-30.6", "1756.00", "-300"; also "1.811,00" / "-30,60" (Italian format).
fn parse_amount(text: &str) -> Option<Decimal> {
    let text = text.replace(['€', ' '], "");
    let normalized = if text.contains(',') { text.replace('.', "").replace(',', ".") } else { text };
    Decimal::from_str(&normalized).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amounts() {
        assert_eq!(parse_amount("-30.6"), Some(Decimal::from_str("-30.6").unwrap()));
        assert_eq!(parse_amount("1756.00"), Some(Decimal::from_str("1756").unwrap()));
        assert_eq!(parse_amount("1.811,00"), Some(Decimal::from_str("1811").unwrap()));
        assert_eq!(parse_amount("-30,60 €"), Some(Decimal::from_str("-30.6").unwrap()));
        assert_eq!(parse_amount("abc"), None);
    }
}
