//! Quick keys: the eight F-keys (F1 to F8) the cashier can press to sell a product at once.
//! Only the product id is stored per key; the name, barcode and price are looked up live, so a
//! price change shows on its key without re-saving it. Pure rules and the storage interface.

use crate::repo::StorageError;

/// F1 to F8.
pub const SLOTS: usize = 8;

/// What a key shows for the product assigned to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickKeyProduct {
    pub id: i64,
    pub name: String,
    pub barcode: String,
    /// The price the customer pays (a variant or alias group member shows its group's price).
    pub price_cents: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuickKeyView {
    Empty,
    Product(QuickKeyProduct),
    /// A product that was assigned but has since been deleted.
    Missing(i64),
}

impl QuickKeyView {
    pub fn product_id(&self) -> Option<i64> {
        match self {
            QuickKeyView::Empty => None,
            QuickKeyView::Product(p) => Some(p.id),
            QuickKeyView::Missing(id) => Some(*id),
        }
    }
}

/// Turns the stored ids into what each key shows; `lookup` finds a product by id.
pub fn build_views(ids: &[Option<i64>], mut lookup: impl FnMut(i64) -> Option<QuickKeyProduct>) -> Vec<QuickKeyView> {
    ids.iter()
        .map(|id| match id {
            None => QuickKeyView::Empty,
            Some(id) => lookup(*id).map_or(QuickKeyView::Missing(*id), QuickKeyView::Product),
        })
        .collect()
}

pub trait QuickKeyRepository: Send + Sync {
    /// Always `SLOTS` entries, F1 first; `None` = nothing assigned.
    fn quick_key_ids(&self) -> Result<Vec<Option<i64>>, StorageError>;
    /// Saves all `SLOTS` keys at once (all or none). The same product may be on several keys.
    fn save_quick_key_ids(&self, ids: &[Option<i64>]) -> Result<(), StorageError>;
}

impl<T: QuickKeyRepository + ?Sized> QuickKeyRepository for std::sync::Arc<T> {
    fn quick_key_ids(&self) -> Result<Vec<Option<i64>>, StorageError> {
        (**self).quick_key_ids()
    }
    fn save_quick_key_ids(&self, ids: &[Option<i64>]) -> Result<(), StorageError> {
        (**self).save_quick_key_ids(ids)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn product(id: i64) -> QuickKeyProduct {
        QuickKeyProduct { id, name: format!("P{id}"), barcode: format!("B{id}"), price_cents: id * 100 }
    }

    #[test]
    fn views_follow_the_stored_ids() {
        let ids = [Some(1), None, Some(99), Some(1)];
        let views = build_views(&ids, |id| (id != 99).then(|| product(id)));
        assert_eq!(views[0], QuickKeyView::Product(product(1)));
        assert_eq!(views[1], QuickKeyView::Empty);
        assert_eq!(views[2], QuickKeyView::Missing(99), "a deleted product is flagged, not silently dropped");
        assert_eq!(views[3].product_id(), Some(1), "the same product can be on two keys");
        assert_eq!(views.iter().map(QuickKeyView::product_id).collect::<Vec<_>>(), ids);
    }
}
