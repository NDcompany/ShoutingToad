//! Flatten JSON-LD blocks into schema.org entity rows and distinct type lists.

use crate::model::SchemaEntity;
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap};

const NOISE_TYPES: &[&str] = &[
    "BreadcrumbList",
    "ListItem",
    "ImageObject",
    "WebPage",
    "WebSite",
    "SearchAction",
    "ReadAction",
    "EntryPoint",
    "PropertyValueSpecification",
    "WebPageElement",
    "SiteNavigationElement",
    "Question",
    "Answer",
    "Offer",
    "AggregateOffer",
    "ImageGallery",
];

fn strip_schema_prefix(s: &str) -> &str {
    let s = s.trim();
    s.strip_prefix("https://schema.org/")
        .or_else(|| s.strip_prefix("http://schema.org/"))
        .unwrap_or(s)
        .trim()
}

fn is_noise_type(t: &str) -> bool {
    t.ends_with("Page") || NOISE_TYPES.contains(&t)
}

fn node_types(obj: &Map<String, Value>) -> Vec<String> {
    let mut out = Vec::new();
    match obj.get("@type") {
        Some(Value::String(s)) => {
            let t = strip_schema_prefix(s);
            if !t.is_empty() {
                out.push(t.to_string());
            }
        }
        Some(Value::Array(arr)) => {
            for v in arr {
                if let Value::String(s) = v {
                    let t = strip_schema_prefix(s);
                    if !t.is_empty() {
                        out.push(t.to_string());
                    }
                }
            }
        }
        _ => {}
    }
    out
}

/// Every distinct `@type` string anywhere in `blocks`, with any schema.org prefix stripped,
/// sorted and deduplicated.
pub fn types(blocks: &[Value]) -> Vec<String> {
    fn walk(v: &Value, set: &mut BTreeSet<String>) {
        match v {
            Value::Array(arr) => {
                for item in arr {
                    walk(item, set);
                }
            }
            Value::Object(obj) => {
                for t in node_types(obj) {
                    set.insert(t);
                }
                for child in obj.values() {
                    walk(child, set);
                }
            }
            _ => {}
        }
    }

    let mut set = BTreeSet::new();
    for block in blocks {
        walk(block, &mut set);
    }
    set.into_iter().collect()
}

fn cut500(s: String) -> String {
    match s.char_indices().nth(500) {
        Some((idx, _)) => s[..idx].to_string(),
        None => s,
    }
}

fn val_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

fn field_str(obj: &Map<String, Value>, key: &str) -> String {
    cut500(obj.get(key).map(val_str).unwrap_or_default())
}

fn field_joined(obj: &Map<String, Value>, key: &str) -> String {
    let Some(v) = obj.get(key) else {
        return String::new();
    };
    let s = match v {
        Value::String(_) | Value::Number(_) => val_str(v),
        Value::Array(arr) => arr
            .iter()
            .map(val_str)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("; "),
        _ => String::new(),
    };
    cut500(s)
}

fn collect_ids<'a>(v: &'a Value, ids: &mut HashMap<&'a str, &'a Map<String, Value>>) {
    match v {
        Value::Array(arr) => {
            for item in arr {
                collect_ids(item, ids);
            }
        }
        Value::Object(obj) => {
            if let Some(Value::String(id)) = obj.get("@id") {
                let id = id.trim();
                // Prefer full node definitions over bare `{"@id": "..."}` references.
                if !id.is_empty() && obj.keys().any(|k| k != "@id") {
                    ids.entry(id).or_insert(obj);
                }
            }
            for child in obj.values() {
                collect_ids(child, ids);
            }
        }
        _ => {}
    }
}

fn resolve_obj<'a>(
    obj: &'a Map<String, Value>,
    ids: &HashMap<&'a str, &'a Map<String, Value>>,
) -> &'a Map<String, Value> {
    if obj.keys().all(|k| k == "@id") {
        if let Some(Value::String(id)) = obj.get("@id") {
            if let Some(&target) = ids.get(id.trim()) {
                return target;
            }
        }
    }
    obj
}

fn extract_address(
    val: &Value,
    ids: &HashMap<&str, &Map<String, Value>>,
) -> (String, String, String, String, String) {
    let obj = match val {
        Value::String(s) => {
            return (
                cut500(s.trim().to_string()),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
            )
        }
        Value::Object(m) => resolve_obj(m, ids),
        Value::Array(arr) => match arr.iter().find_map(|v| v.as_object()) {
            Some(m) => resolve_obj(m, ids),
            None => {
                if let Some(s) = arr.iter().find_map(|v| v.as_str()) {
                    return (
                        cut500(s.trim().to_string()),
                        String::new(),
                        String::new(),
                        String::new(),
                        String::new(),
                    );
                }
                return Default::default();
            }
        },
        _ => return Default::default(),
    };
    let country = match obj.get("addressCountry") {
        Some(Value::Object(m)) => field_str(m, "name"),
        Some(v) => cut500(val_str(v)),
        None => String::new(),
    };
    (
        field_str(obj, "streetAddress"),
        field_str(obj, "addressLocality"),
        field_str(obj, "addressRegion"),
        field_str(obj, "postalCode"),
        country,
    )
}

fn format_spec(
    obj: &Map<String, Value>,
    ids: &HashMap<&str, &Map<String, Value>>,
) -> Option<String> {
    let obj = resolve_obj(obj, ids);
    let mut days = Vec::new();
    match obj.get("dayOfWeek") {
        Some(Value::String(s)) => {
            let short: String = s
                .rsplit('/')
                .next()
                .unwrap_or(s)
                .trim()
                .chars()
                .take(3)
                .collect();
            if !short.is_empty() {
                days.push(short);
            }
        }
        Some(Value::Array(arr)) => {
            for v in arr {
                if let Value::String(s) = v {
                    let short: String = s
                        .rsplit('/')
                        .next()
                        .unwrap_or(s)
                        .trim()
                        .chars()
                        .take(3)
                        .collect();
                    if !short.is_empty() {
                        days.push(short);
                    }
                }
            }
        }
        _ => {}
    }
    let opens = field_str(obj, "opens");
    let closes = field_str(obj, "closes");
    if opens.is_empty() || closes.is_empty() {
        return None;
    }
    if days.is_empty() {
        Some(format!("{opens}-{closes}"))
    } else {
        Some(format!("{} {opens}-{closes}", days.join(",")))
    }
}

fn extract_opening_hours(
    obj: &Map<String, Value>,
    ids: &HashMap<&str, &Map<String, Value>>,
) -> String {
    let direct = field_joined(obj, "openingHours");
    if !direct.is_empty() {
        return direct;
    }
    let specs: Vec<String> = match obj.get("openingHoursSpecification") {
        Some(Value::Object(m)) => format_spec(m, ids).into_iter().collect(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|v| v.as_object())
            .filter_map(|m| format_spec(m, ids))
            .collect(),
        _ => Vec::new(),
    };
    cut500(specs.join("; "))
}

fn build_entity(
    block: usize,
    obj: &Map<String, Value>,
    ids: &HashMap<&str, &Map<String, Value>>,
) -> Option<SchemaEntity> {
    let types_list = node_types(obj);
    if types_list.is_empty() || types_list.iter().all(|t| is_noise_type(t)) {
        return None;
    }
    let direct_addr = obj
        .get("address")
        .filter(|v| !v.is_null())
        .map(|v| extract_address(v, ids))
        .unwrap_or_default();
    let (street, locality, region, postal_code, country) = if direct_addr != Default::default() {
        direct_addr
    } else if let Some(loc_addr) = obj
        .get("location")
        .and_then(|v| v.as_object())
        .map(|m| resolve_obj(m, ids))
        .and_then(|m| m.get("address"))
        .filter(|v| !v.is_null())
    {
        extract_address(loc_addr, ids)
    } else {
        Default::default()
    };

    Some(SchemaEntity {
        block,
        types: cut500(types_list.join("; ")),
        name: field_str(obj, "name"),
        telephone: field_str(obj, "telephone"),
        street,
        locality,
        region,
        postal_code,
        country,
        opening_hours: extract_opening_hours(obj, ids),
        price_range: field_str(obj, "priceRange"),
        same_as: field_joined(obj, "sameAs"),
        id: field_str(obj, "@id"),
    })
}

fn collect_block_nodes<'a>(v: &'a Value, out: &mut Vec<&'a Map<String, Value>>) {
    match v {
        Value::Object(obj) => {
            if obj.contains_key("@type") {
                out.push(obj);
            }
            if let Some(Value::Array(graph)) = obj.get("@graph") {
                for item in graph {
                    if let Value::Object(m) = item {
                        if m.contains_key("@type") {
                            out.push(m);
                        }
                    }
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                if let Value::Object(obj) = item {
                    if obj.contains_key("@type") {
                        out.push(obj);
                    }
                    if let Some(Value::Array(graph)) = obj.get("@graph") {
                        for g in graph {
                            if let Value::Object(m) = g {
                                if m.contains_key("@type") {
                                    out.push(m);
                                }
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

/// Flatten JSON-LD blocks into entity rows, skipping boilerplate page/navigation types.
pub fn entities(blocks: &[Value]) -> Vec<SchemaEntity> {
    let mut ids = HashMap::new();
    for block in blocks {
        collect_ids(block, &mut ids);
    }
    let mut out = Vec::new();
    for (block_idx, block) in blocks.iter().enumerate() {
        let mut nodes = Vec::new();
        collect_block_nodes(block, &mut nodes);
        for node in nodes {
            if let Some(entity) = build_entity(block_idx, node, &ids) {
                out.push(entity);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn graph_with_local_business_and_noise_filtering() {
        let blocks = vec![json!({
            "@context": "https://schema.org",
            "@graph": [
                {
                    "@type": "Organization",
                    "@id": "#org",
                    "name": "Acme Corp"
                },
                {
                    "@type": "https://schema.org/WebSite",
                    "name": "Acme Site"
                },
                {
                    "@type": "LocalBusiness",
                    "@id": "#biz",
                    "name": "Acme Shop",
                    "telephone": "+31 30 123 4567",
                    "address": {
                        "@type": "PostalAddress",
                        "streetAddress": "Oudegracht 10",
                        "addressLocality": "Utrecht",
                        "addressRegion": "UT",
                        "postalCode": "3511",
                        "addressCountry": "NL"
                    },
                    "openingHoursSpecification": [
                        {
                            "@type": "OpeningHoursSpecification",
                            "dayOfWeek": ["https://schema.org/Monday", "Tuesday"],
                            "opens": "09:00",
                            "closes": "17:00"
                        },
                        {
                            "@type": "OpeningHoursSpecification",
                            "dayOfWeek": "https://schema.org/Saturday",
                            "opens": "10:00",
                            "closes": "14:00"
                        }
                    ],
                    "priceRange": "$$",
                    "sameAs": ["https://example.com/a", "https://example.com/b"]
                }
            ]
        })];

        let rows = entities(&blocks);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].types, "Organization");
        assert_eq!(rows[0].name, "Acme Corp");
        assert_eq!(rows[0].id, "#org");

        let biz = &rows[1];
        assert_eq!(biz.block, 0);
        assert_eq!(biz.types, "LocalBusiness");
        assert_eq!(biz.name, "Acme Shop");
        assert_eq!(biz.telephone, "+31 30 123 4567");
        assert_eq!(biz.street, "Oudegracht 10");
        assert_eq!(biz.locality, "Utrecht");
        assert_eq!(biz.region, "UT");
        assert_eq!(biz.postal_code, "3511");
        assert_eq!(biz.country, "NL");
        assert_eq!(biz.opening_hours, "Mon,Tue 09:00-17:00; Sat 10:00-14:00");
        assert_eq!(biz.price_range, "$$");
        assert_eq!(biz.same_as, "https://example.com/a; https://example.com/b");
        assert_eq!(biz.id, "#biz");
    }

    #[test]
    fn address_id_reference_resolves_across_blocks() {
        let blocks = vec![
            json!({
                "@type": "LocalBusiness",
                "name": "Ref Biz",
                "address": {"@id": "#a"}
            }),
            json!({
                "@type": "PostalAddress",
                "@id": "#a",
                "streetAddress": "Damrak 1",
                "addressLocality": "Amsterdam",
                "addressCountry": {"@type": "Country", "name": "NL"}
            }),
        ];

        let rows = entities(&blocks);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].street, "Damrak 1");
        assert_eq!(rows[0].locality, "Amsterdam");
        assert_eq!(rows[0].country, "NL");
    }

    #[test]
    fn plain_string_address_lands_in_street() {
        let blocks = vec![json!({
            "@type": "Organization",
            "name": "String Addr",
            "address": "  42 Pond Lane, London  "
        })];

        let rows = entities(&blocks);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].street, "42 Pond Lane, London");
        assert_eq!(rows[0].locality, "");
    }

    #[test]
    fn types_finds_nested_types_and_strips_prefix() {
        let blocks = vec![json!({
            "@type": "https://schema.org/Product",
            "name": "Widget",
            "offers": {
                "@type": "http://schema.org/Offer",
                "price": 19.99
            }
        })];

        assert_eq!(types(&blocks), vec!["Offer", "Product"]);
    }

    #[test]
    fn odd_shapes_do_not_panic_and_give_no_rows() {
        let blocks = vec![json!(null), json!([1, 2]), json!({"@type": 5})];
        assert!(entities(&blocks).is_empty());
        assert!(types(&blocks).is_empty());
    }
}
