use std::fmt;
use std::str::FromStr;

use chrono::NaiveDate;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;

use crate::{Error, Result};

/// An exact quantity: `minor / unit` (unit = 10^decimals of the asset).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Amount {
    pub minor: i64,
    pub unit: i64,
}

impl Amount {
    pub fn new(minor: i64, unit: i64) -> Amount {
        Amount { minor, unit }
    }

    pub fn zero(unit: i64) -> Amount {
        Amount { minor: 0, unit }
    }

    /// Exact conversion: fails when `value` has more decimals than the unit allows.
    pub fn from_decimal(value: Decimal, unit: i64) -> Result<Amount> {
        let scaled = value * Decimal::from(unit);
        if scaled.fract() != Decimal::ZERO {
            return Err(Error::Invalid(format!("{value} has more decimals than allowed (unit {unit})")));
        }
        let minor = scaled.to_i64().ok_or_else(|| Error::Invalid(format!("{value} is out of range")))?;
        Ok(Amount { minor, unit })
    }

    pub fn to_decimal(self) -> Decimal {
        Decimal::from(self.minor) / Decimal::from(self.unit)
    }

    pub fn decimals(self) -> u32 {
        let mut decimals = 0;
        let mut unit = self.unit;
        while unit > 1 {
            unit /= 10;
            decimals += 1;
        }
        decimals
    }

    pub fn is_zero(self) -> bool {
        self.minor == 0
    }

    pub fn abs(self) -> Amount {
        Amount { minor: self.minor.abs(), unit: self.unit }
    }
}

impl std::ops::Add for Amount {
    type Output = Amount;
    fn add(self, other: Amount) -> Amount {
        assert_eq!(self.unit, other.unit, "adding amounts of different units");
        Amount { minor: self.minor + other.minor, unit: self.unit }
    }
}

impl std::ops::Neg for Amount {
    type Output = Amount;
    fn neg(self) -> Amount {
        Amount { minor: -self.minor, unit: self.unit }
    }
}

impl fmt::Display for Amount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut d = self.to_decimal();
        d.rescale(self.decimals());
        write!(f, "{d}")
    }
}

macro_rules! text_enum {
    ($name:ident { $($variant:ident = $text:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name { $($variant),+ }

        impl $name {
            pub fn as_str(self) -> &'static str {
                match self { $($name::$variant => $text),+ }
            }
        }

        impl FromStr for $name {
            type Err = Error;
            fn from_str(s: &str) -> Result<$name> {
                match s {
                    $($text => Ok($name::$variant),)+
                    other => Err(Error::Invalid(format!("unknown {} {other:?}", stringify!($name)))),
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

text_enum!(AccountKind { Bank = "bank", Broker = "broker", Cash = "cash", Wallet = "wallet" });
text_enum!(AssetKind { Currency = "currency", Etf = "etf", Crypto = "crypto" });
text_enum!(CategoryKind { Flow = "flow", Transfer = "transfer", Trade = "trade", Adjustment = "adjustment" });
text_enum!(TxnStatus { Ok = "ok", Unmatched = "unmatched" });

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub id: i64,
    pub name: String,
    pub kind: AccountKind,
    pub import_profile: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub code: String,
    pub kind: AssetKind,
    pub decimals: u32,
    pub unit: i64,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leg {
    pub id: i64,
    pub transaction_id: i64,
    pub account: String,
    pub asset: String,
    pub date: NaiveDate,
    pub qty: Amount,
    pub source_ref: Option<String>,
    /// Key of the bank row this leg was imported from (unique).
    pub import_ref: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transaction {
    pub id: i64,
    pub category: String,
    pub subcategory: String,
    pub kind: CategoryKind,
    pub description: String,
    pub status: TxnStatus,
    pub source: String,
    pub legs: Vec<Leg>,
}

impl Transaction {
    /// Date of the transaction: the earliest leg date.
    pub fn date(&self) -> Option<NaiveDate> {
        self.legs.iter().map(|l| l.date).min()
    }
}

/// A leg to be written; `qty` is converted exactly to the asset's minor units.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewLeg {
    pub account: String,
    pub asset: String,
    pub date: NaiveDate,
    pub qty: Decimal,
    /// Key of the bank row for imported legs; a key can be stored only once.
    pub import_ref: Option<String>,
}

impl NewLeg {
    pub fn new(account: &str, asset: &str, date: NaiveDate, qty: Decimal) -> NewLeg {
        NewLeg { account: account.to_string(), asset: asset.to_string(), date, qty, import_ref: None }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Price {
    pub asset: String,
    pub date: NaiveDate,
    pub close: Decimal,
    pub source: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amount_exact_conversion() {
        let a = Amount::from_decimal(Decimal::from_str("-148.50").unwrap(), 100).unwrap();
        assert_eq!(a, Amount::new(-14850, 100));
        assert_eq!(a.to_string(), "-148.50");
        let crypto = Amount::from_decimal(Decimal::from_str("0.16826631").unwrap(), 100_000_000).unwrap();
        assert_eq!(crypto.minor, 16_826_631);
        assert!(Amount::from_decimal(Decimal::from_str("-0.599").unwrap(), 100).is_err());
    }
}
