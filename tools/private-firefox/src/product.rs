//! A suggestion identifies a public listing, not a checkout session. The phone
//! and this process each resolve the same small registry. No URLs from chat.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Merchant {
    HomeDepot,
    Amazon,
    Walmart,
    Target,
    Sandbox,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Product<'a> {
    merchant: Merchant,
    item: &'a str,
    quantity: u8,
}

impl<'a> Product<'a> {
    pub fn parse(value: &'a str) -> Option<Self> {
        let mut parts = value.strip_prefix("item/v1/")?.split('/');
        let (store, item, count) = (parts.next()?, parts.next()?, parts.next()?);
        if parts.next().is_some() || !matches!(count.as_bytes(), [b'1'..=b'9']) {
            return None;
        }
        let numeric = !item.starts_with('0') && item.bytes().all(|b| b.is_ascii_digit());
        let merchant = match store {
            "homedepot" if numeric && item.len() == 9 => Merchant::HomeDepot,
            "amazon"
                if item.len() == 10
                    && item
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()) =>
            {
                Merchant::Amazon
            }
            "walmart" if numeric && (5..=15).contains(&item.len()) => Merchant::Walmart,
            "target" if numeric && item.len() == 8 => Merchant::Target,
            "sandbox" if item == "flat-stone-34-white" && count == "1" => Merchant::Sandbox,
            _ => return None,
        };
        Some(Self {
            merchant,
            item,
            quantity: count.as_bytes()[0] - b'0',
        })
    }

    pub fn sandbox(self) -> bool {
        self.merchant == Merchant::Sandbox
    }

    /// Never add to cart on navigation. Quantity is a review hint only. Some
    /// retailers redirect to other sellers, so the user must check the result.
    pub fn listing(self) -> Option<String> {
        let base = match self.merchant {
            Merchant::HomeDepot => "https://www.homedepot.com/s/",
            Merchant::Amazon => "https://www.amazon.com/dp/",
            Merchant::Walmart => "https://www.walmart.com/ip/",
            Merchant::Target => "https://www.target.com/p/-/A-",
            Merchant::Sandbox => return None,
        };
        Some(format!("{base}{}", self.item))
    }
}

pub fn suggest(store: &str, id: &str, count: u8) -> anyhow::Result<String> {
    let path = format!("item/v1/{store}/{id}/{count}");
    let item = Product::parse(&path).ok_or_else(|| {
        anyhow::anyhow!("expected a supported store, public item ID and quantity 1–9")
    })?;
    let name = match item.merchant {
        Merchant::HomeDepot => "Home Depot",
        Merchant::Amazon => "Amazon",
        Merchant::Walmart => "Walmart",
        Merchant::Target => "Target",
        Merchant::Sandbox => "test store (no charge)",
    };
    Ok(format!(
        "[Review {name} · {} × {} in Private Firefox](jcode-private://{path})",
        item.quantity, item.item
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listing_only_no_cart_or_checkout_parameters() {
        for (key, expected) in [
            (
                "homedepot/329867052/1",
                "https://www.homedepot.com/s/329867052",
            ),
            (
                "amazon/B0A1B2C3D4/3",
                "https://www.amazon.com/dp/B0A1B2C3D4",
            ),
            ("target/12345678/9", "https://www.target.com/p/-/A-12345678"),
            (
                "walmart/123456789012345/2",
                "https://www.walmart.com/ip/123456789012345",
            ),
        ] {
            let path = format!("item/v1/{key}");
            assert_eq!(
                Product::parse(&path).unwrap().listing().as_deref(),
                Some(expected)
            );
        }
        let test = Product::parse("item/v1/sandbox/flat-stone-34-white/1").unwrap();
        assert!(test.sandbox() && test.listing().is_none());
        assert_eq!(
            suggest("homedepot", "329867052", 1).unwrap(),
            "[Review Home Depot · 1 × 329867052 in Private Firefox](jcode-private://item/v1/homedepot/329867052/1)"
        );
    }

    #[test]
    fn suggestions_cannot_include_routing_secrets_or_instructions() {
        for bad in [
            "",
            "https://a.example",
            "item/v2/target/12345678/1",
            "item/v1/target/12345678/1/",
            "item/v1/target/12345678/1?buy",
            "item/v1/target/12345678/1#token",
            "item/v1/target/12345678/01",
            "item/v1/amazon/ABCDEFGHIJ/0",
            "item/v1/amazon/ABcdEFGHIJ/1",
            "item/v1/amazon/1234567890/10",
            "item/v1/homedepot/32986705\n/1",
            "item/v1/homedepot/329867052/１",
            "item/v1/homedepot/329867052/1\0",
            "item/v1/walmart/%2f12/1",
            "item/v1/walmart/../1",
            "item/v1/walmart/012345/1",
            "item/v1/other/12345/1",
            "item/v1/sandbox/flat-stone-34-white/2",
            "item/v1/sandbox/other/1",
        ] {
            assert!(Product::parse(bad).is_none(), "{bad:?}");
        }
        assert!(suggest("amazon", "a](https://x.example)", 1).is_err());
    }
}
