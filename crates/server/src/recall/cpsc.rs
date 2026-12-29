//! US CPSC recalls (public domain): `GET {CPSC_URL}?format=json&
//! LastPublishDateStart=…&LastPublishDateEnd=…` answers a JSON array of
//! recalls (Programmer's Guide v1.4). Only dates are sent, never anything
//! about a device. Every field is read defensively: a record without an id
//! or a title is skipped, anything not of the expected type is ignored.

use manualhive_core::recall::barcodes_in;
use manualhive_db::recalls::{NewRecall, Source, official_url};
use serde_json::Value;

/// The query of one date window (`YYYY-MM-DD`, both inclusive).
pub fn query(start: &str, end: &str) -> String {
    format!("format=json&LastPublishDateStart={start}&LastPublishDateEnd={end}")
}

/// Why an answer could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError(pub String);

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

fn text(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.trim().to_owned(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// The `key` texts of every object in the array `list`.
fn names(v: &Value, list: &str, key: &str) -> Vec<String> {
    v.get(list)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|o| text(o, key))
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn join(parts: &[String], sep: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for p in parts {
        if !out.contains(&p.as_str()) {
            out.push(p);
        }
    }
    out.join(sep)
}

/// One record.
fn record(v: &Value) -> Option<NewRecall> {
    let id = text(v, "RecallID");
    let id = if id.is_empty() {
        text(v, "RecallNumber")
    } else {
        id
    };
    let title = text(v, "Title");
    if id.is_empty() || title.is_empty() {
        return None;
    }
    let date = text(v, "RecallDate");
    let date = date.get(..10).map(str::to_owned);
    let mut brand = names(v, "Manufacturers", "Name");
    brand.extend(names(v, "Importers", "Name"));
    brand.extend(names(v, "Distributors", "Name"));
    let product = names(v, "Products", "Name");
    let model = names(v, "Products", "Model");
    let mut details = names(v, "Products", "Description");
    let description = text(v, "Description");
    if !description.is_empty() {
        details.push(description);
    }
    let mut barcodes: Vec<String> = Vec::new();
    if let Some(list) = v.get("ProductUPCs").and_then(Value::as_array) {
        for o in list {
            let raw = match o {
                Value::String(s) => s.clone(),
                Value::Object(m) => m
                    .values()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" "),
                _ => String::new(),
            };
            for b in barcodes_in(&raw) {
                if !barcodes.contains(&b) {
                    barcodes.push(b);
                }
            }
        }
    }
    // Only a link to CPSC's own sites is kept (a changed or tampered
    // answer cannot put another site behind "Official notice").
    let url = official_url(Source::Cpsc, &text(v, "URL"));
    Some(NewRecall {
        source_id: id,
        recall_date: date,
        title,
        brand: join(&brand, "; "),
        product: join(&product, "; "),
        model: join(&model, "; "),
        details: join(&details, "\n"),
        barcodes,
        hazard: join(&names(v, "Hazards", "Name"), "\n"),
        remedy: join(&names(v, "Remedies", "Name"), "\n"),
        url,
    })
}

/// The recalls of one answer. Not a JSON array (an error page, a changed
/// format) is an error; records that cannot be read are skipped.
pub fn parse(body: &[u8]) -> Result<Vec<NewRecall>, ParseError> {
    let v: Value = serde_json::from_slice(body)
        .map_err(|e| ParseError(format!("the CPSC answer is not JSON ({e})")))?;
    let Value::Array(items) = v else {
        return Err(ParseError(
            "the CPSC answer is not a list of recalls (format changed?)".into(),
        ));
    };
    Ok(items.iter().filter_map(record).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_record_and_skips_broken_ones() {
        let body = br#"[
          {"RecallID": 11116, "RecallNumber": "27140", "RecallDate": "2026-12-18T00:00:00",
           "Title": "Black & Decker Recalls DEWALT Circular Saw Blades",
           "Description": "Models DWA11060 and DWA11080.",
           "URL": "https://www.cpsc.gov/Recalls/2027/x",
           "Products": [{"Name": "DEWALT DWA11060 Saw Blades", "Model": "", "Description": "10 inch"}],
           "Manufacturers": [], "Importers": [{"Name": "Acme Imports"}],
           "Distributors": null,
           "ProductUPCs": [{"UPC": "885911123456"}, {"UPC": "036000291452"}],
           "Hazards": [{"Name": "Teeth can detach."}],
           "Remedies": [{"Name": "Stop using and contact DEWALT."}],
           "Images": [{"URL": "https://www.cpsc.gov/s3fs-public/x.jpg"}]},
          {"RecallID": 1, "Title": ""},
          {"Title": "no id"},
          "garbage",
          {"RecallID": "7", "Title": "String id", "Products": "not a list"}
        ]"#;
        let r = parse(body).unwrap();
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].source_id, "11116");
        assert_eq!(r[0].recall_date.as_deref(), Some("2026-12-18"));
        assert_eq!(r[0].brand, "Acme Imports");
        assert_eq!(r[0].product, "DEWALT DWA11060 Saw Blades");
        assert_eq!(r[0].details, "10 inch\nModels DWA11060 and DWA11080.");
        // Only valid GTINs.
        assert_eq!(r[0].barcodes, ["036000291452"]);
        assert_eq!(r[0].hazard, "Teeth can detach.");
        assert_eq!(r[1].source_id, "7");
        assert!(r[1].product.is_empty());
        assert_eq!(
            r[0].url.as_deref(),
            Some("https://www.cpsc.gov/Recalls/2027/x")
        );
        assert!(parse(b"[]").unwrap().is_empty());
        assert!(parse(b"<html>maintenance</html>").is_err());
        assert!(parse(br#"{"error": "x"}"#).is_err());
    }

    #[test]
    fn only_links_to_cpsc_sites_are_kept() {
        let one = |url: &str| {
            let body = format!(r#"[{{"RecallID": 1, "Title": "T", "URL": {url:?}}}]"#);
            parse(body.as_bytes()).unwrap().remove(0).url
        };
        for ok in [
            "https://www.cpsc.gov/Recalls/2027/x",
            "https://cpsc.gov/Recalls/1",
            "https://www.saferproducts.gov/x",
            "https://saferproducts.gov/x",
            "https://WWW.CPSC.GOV/Recalls/2",
        ] {
            assert!(one(ok).is_some(), "{ok}");
        }
        for bad in [
            "https://cpsc-recalls.example/claim-your-refund",
            "https://www.cpsc.gov.evil.example/Recalls/1",
            "https://evilcpsc.gov/x",
            "http://www.cpsc.gov/Recalls/1",
            "https://www.cpsc.gov:8443/Recalls/1",
            "https://user@www.cpsc.gov/Recalls/1",
            "javascript:alert(1)",
            "",
        ] {
            assert_eq!(one(bad), None, "{bad}");
        }
    }
}
