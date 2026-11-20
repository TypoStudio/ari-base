use super::identity::AccountId;
use super::model::{BillingKind, Price};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Tokens {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl Tokens {
    pub fn checked_add(self, other: Self) -> Result<Self, &'static str> {
        Ok(Self {
            input: self
                .input
                .checked_add(other.input)
                .ok_or("token overflow")?,
            output: self
                .output
                .checked_add(other.output)
                .ok_or("token overflow")?,
            cache_read: self
                .cache_read
                .checked_add(other.cache_read)
                .ok_or("token overflow")?,
            cache_write: self
                .cache_write
                .checked_add(other.cache_write)
                .ok_or("token overflow")?,
        })
    }
}

/// Rounded USD millionths. Reported cost wins. A known zero is distinct from an unknown cost.
/// Cache prices are not part of the plan's Price shape, so a cached request needs reported cost.
pub fn cost_micros(
    tokens: Tokens,
    reported: Option<u64>,
    price: Option<Price>,
) -> Result<Option<u64>, &'static str> {
    if let Some(cost) = reported {
        return Ok(Some(cost));
    }
    let Some(price) = price else {
        return Ok(None);
    };
    if !price.in_per_m_tok.is_finite()
        || price.in_per_m_tok < 0.0
        || !price.out_per_m_tok.is_finite()
        || price.out_per_m_tok < 0.0
    {
        return Err("invalid token price");
    }
    if tokens.cache_read != 0 || tokens.cache_write != 0 {
        return Ok(None);
    }
    // USD / million tokens × tokens × million micros / USD: scale factors cancel.
    let cost = (tokens.input as f64 * price.in_per_m_tok
        + tokens.output as f64 * price.out_per_m_tok)
        .round();
    if !cost.is_finite() || cost >= 18_446_744_073_709_551_616.0 {
        return Err("cost overflow");
    }
    Ok(Some(cost as u64))
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Totals {
    pub tokens: Tokens,
    pub records: u64,
    pub known_cost_micros: u64,
    pub unpriced_records: u64,
}

impl Totals {
    pub fn complete_cost_micros(&self) -> Option<u64> {
        (self.unpriced_records == 0).then_some(self.known_cost_micros)
    }
}

/// In-memory arithmetic only. The ledger owns deduplication, persistence and date/model grouping.
#[derive(Default)]
pub struct UsageTotals(BTreeMap<AccountId, Totals>);

impl UsageTotals {
    pub fn get(&self, id: &AccountId) -> Option<&Totals> {
        self.0.get(id)
    }

    /// Returns false for subscriptions: §5.6 tracks their limit flag, not token/cost counters.
    /// Overflow is atomic: the previous totals survive unchanged.
    pub fn record(
        &mut self,
        id: &AccountId,
        billing: BillingKind,
        tokens: Tokens,
        reported: Option<u64>,
        price: Option<Price>,
    ) -> Result<bool, &'static str> {
        if billing == BillingKind::Subscription {
            return Ok(false);
        }
        let cost = cost_micros(tokens, reported, price)?;
        let mut next = self.0.get(id).cloned().unwrap_or_default();
        next.tokens = next.tokens.checked_add(tokens)?;
        next.records = next.records.checked_add(1).ok_or("record overflow")?;
        if let Some(cost) = cost {
            next.known_cost_micros = next
                .known_cost_micros
                .checked_add(cost)
                .ok_or("cost overflow")?;
        } else {
            next.unpriced_records = next
                .unpriced_records
                .checked_add(1)
                .ok_or("record overflow")?;
        }
        self.0.insert(id.clone(), next);
        Ok(true)
    }
}
