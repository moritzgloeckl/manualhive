//! EU Safety Gate (European Commission, CC BY 4.0 with attribution): the
//! undocumented public XML downloads. `{base}/list/xml/en` lists every
//! weekly report; `{base}/detail/xml/{id}?language=en&search=WEB_REPORT%7C:%7C{id},`
//! is one report's notifications. Only the report id is sent.
//!
//! The format may change without notice, so everything fails soft: the
//! XML is parsed without DTD support (no entities, nothing external is
//! ever loaded) and with a node limit, the root element must be
//! `Safety-Gate`, and a notification without a case number or product is
//! skipped. Report ids are taken from the listed URL's path only; the URL
//! itself is never followed. Pictures are ignored.

use manualhive_core::recall::barcodes_in;
use manualhive_db::recalls::NewRecall;
use roxmltree::{Document, Node, ParsingOptions};

pub use super::cpsc::ParseError;

/// Most XML nodes read from one answer.
pub const MAX_NODES: u32 = 2_000_000;

/// The path of the report list, after the base URL.
pub const LIST_PATH: &str = "/list/xml/en";

/// The path and query of report `id`'s details, after the base URL.
pub fn detail_path(id: &str) -> (String, String) {
    (
        format!("/detail/xml/{id}"),
        format!("language=en&search=WEB_REPORT%7C:%7C{id},"),
    )
}

/// One listed weekly report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// Digits only.
    pub id: String,
    /// `YYYY-MM-DD`.
    pub published: Option<String>,
}

fn parse_doc(body: &[u8]) -> Result<String, ParseError> {
    std::str::from_utf8(body)
        .map(str::to_owned)
        .map_err(|_| ParseError("the Safety Gate answer is not UTF-8 text".into()))
}

fn document(text: &str) -> Result<Document<'_>, ParseError> {
    let doc = Document::parse_with_options(
        text,
        ParsingOptions {
            allow_dtd: false,
            nodes_limit: MAX_NODES,
        },
    )
    .map_err(|e| ParseError(format!("the Safety Gate answer is not readable XML ({e})")))?;
    if doc.root_element().tag_name().name() != "Safety-Gate" {
        return Err(ParseError(
            "the Safety Gate answer has an unexpected format (format changed?)".into(),
        ));
    }
    Ok(doc)
}

fn child_text(n: Node<'_, '_>, name: &str) -> String {
    n.children()
        .find(|c| c.is_element() && c.tag_name().name() == name)
        .map(|c| {
            c.descendants()
                .filter(Node::is_text)
                .filter_map(|t| t.text())
                .collect::<String>()
        })
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .unwrap_or_default()
}

/// `dd/mm/yyyy` or `dd-mm-yyyy` → `yyyy-mm-dd`.
pub fn eu_date(s: &str) -> Option<String> {
    let parts: Vec<&str> = s.trim().split(['/', '-']).collect();
    let [d, m, y] = parts.as_slice() else {
        return None;
    };
    let (d, m, y): (u32, u32, u32) = (d.parse().ok()?, m.parse().ok()?, y.parse().ok()?);
    let date = format!("{y:04}-{m:02}-{d:02}");
    manualhive_core::recall::day_number(&date).map(|_| date)
}

/// The id in a listed report URL (`…/detail/xml/{digits}…`).
fn report_id(url: &str) -> Option<String> {
    let rest = url.split("/detail/xml/").nth(1)?;
    let id: String = rest.chars().take_while(char::is_ascii_digit).collect();
    (!id.is_empty() && id.len() <= 20).then_some(id)
}

/// The weekly reports of the list.
pub fn parse_list(body: &[u8]) -> Result<Vec<Report>, ParseError> {
    let text = parse_doc(body)?;
    let doc = document(&text)?;
    let mut out: Vec<Report> = Vec::new();
    for n in doc
        .root_element()
        .children()
        .filter(|c| c.is_element() && c.tag_name().name() == "weeklyReport")
    {
        let Some(id) = report_id(&child_text(n, "URL")) else {
            continue;
        };
        if out.iter().any(|r| r.id == id) {
            continue;
        }
        out.push(Report {
            id,
            published: eu_date(&child_text(n, "publicationDate")),
        });
    }
    Ok(out)
}

/// "Category of measure(s): Recall of the product from end users" parts,
/// without repeats.
fn measures(text: &str) -> String {
    const KEY: &str = "Category of measure(s):";
    let mut out: Vec<String> = Vec::new();
    for part in text.split(KEY).skip(1) {
        let m = part
            .split("Date of entry into force")
            .next()
            .unwrap_or("")
            .split("Type of economic operator")
            .next()
            .unwrap_or("")
            .trim()
            .to_owned();
        if !m.is_empty() && !out.contains(&m) {
            out.push(m);
        }
    }
    if out.is_empty() {
        text.trim().to_owned()
    } else {
        out.join("; ")
    }
}

/// The official alert page (only on the Commission's own site).
fn official_url(reference: &str) -> Option<String> {
    manualhive_db::recalls::official_url(manualhive_db::recalls::Source::SafetyGate, reference)
}

/// The notifications of one weekly report.
pub fn parse_detail(body: &[u8]) -> Result<Vec<NewRecall>, ParseError> {
    let text = parse_doc(body)?;
    let doc = document(&text)?;
    let mut out = Vec::new();
    for n in doc
        .root_element()
        .children()
        .filter(|c| c.is_element() && c.tag_name().name() == "notifications")
    {
        let case = child_text(n, "caseNumber");
        let product = child_text(n, "product");
        let name = child_text(n, "name");
        let brand = child_text(n, "brand");
        if case.is_empty() || (product.is_empty() && name.is_empty()) {
            continue;
        }
        let mut title = product.clone();
        let what = [brand.as_str(), name.as_str()]
            .iter()
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("unknown"))
            .copied()
            .collect::<Vec<_>>()
            .join(" ");
        if !what.is_empty() {
            if !title.is_empty() {
                title.push_str(" \u{2013} ");
            }
            title.push_str(&what);
        }
        let risk = child_text(n, "riskType");
        let danger = child_text(n, "danger");
        let hazard = match (risk.is_empty(), danger.is_empty()) {
            (false, false) => format!("{risk}: {danger}"),
            (false, true) => risk,
            _ => danger,
        };
        let mut details = child_text(n, "description");
        let batch = child_text(n, "batchNumber");
        if !batch.is_empty() {
            details.push_str(&format!("\nBatch: {batch}"));
        }
        out.push(NewRecall {
            source_id: case,
            recall_date: eu_date(&child_text(n, "publicationDate")),
            title,
            brand: if brand.eq_ignore_ascii_case("unknown") {
                String::new()
            } else {
                brand
            },
            product: [product, name]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("; "),
            model: child_text(n, "type_numberOfModel"),
            details: details.trim().to_owned(),
            barcodes: barcodes_in(&child_text(n, "barcode")),
            hazard,
            remedy: measures(&child_text(n, "measures")),
            url: official_url(&child_text(n, "reference")),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DETAIL: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Safety-Gate>
      <report_language>en</report_language>
      <notifications xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xsi:type="x">
        <caseNumber>SR/03768/26</caseNumber>
        <publicationDate>15-12-2026</publicationDate>
        <reference><![CDATA[https://ec.europa.eu/safety-gate-alerts/screen/webReport/alertDetail/10119015]]></reference>
        <category><![CDATA[Protective equipment]]></category>
        <product><![CDATA[Bicycle helmet]]></product>
        <brand><![CDATA[VERVE ]]></brand>
        <name><![CDATA[Bike Helmet]]></name>
        <type_numberOfModel><![CDATA[207089  ]]></type_numberOfModel>
        <batchNumber xsi:nil="true"/>
        <barcode><![CDATA[5390946202602]]></barcode>
        <riskType><![CDATA[Injuries]]></riskType>
        <danger><![CDATA[The shock absorption capacity is insufficient.]]></danger>
        <measures><![CDATA[Type of economic operator taking notified measure(s): ManufacturerCategory of measure(s): Recall of the product from end usersDate of entry into force: 08/12/2026Type of economic operator taking notified measure(s): ManufacturerCategory of measure(s): Withdrawal of the product from the marketDate of entry into force: 23/11/2026Type of economic operator taking notified measure(s): ManufacturerCategory of measure(s): Recall of the product from end usersDate of entry into force: 08/12/2026]]></measures>
        <URLrecall>https://shop.example/recall</URLrecall>
        <description><![CDATA[Colour: Black]]></description>
        <pictures><picture><![CDATA[https://ec.europa.eu/x/image/1]]></picture></pictures>
      </notifications>
      <notifications><caseNumber/><product>No case</product></notifications>
    </Safety-Gate>"#;

    #[test]
    fn reads_a_report() {
        let r = parse_detail(DETAIL.as_bytes()).unwrap();
        assert_eq!(r.len(), 1);
        let n = &r[0];
        assert_eq!(n.source_id, "SR/03768/26");
        assert_eq!(n.recall_date.as_deref(), Some("2026-12-15"));
        assert_eq!(n.title, "Bicycle helmet \u{2013} VERVE Bike Helmet");
        assert_eq!(n.brand, "VERVE");
        assert_eq!(n.model, "207089");
        assert_eq!(n.barcodes, ["5390946202602"]);
        assert_eq!(
            n.remedy,
            "Recall of the product from end users; Withdrawal of the product from the market"
        );
        assert_eq!(
            n.url.as_deref(),
            Some("https://ec.europa.eu/safety-gate-alerts/screen/webReport/alertDetail/10119015")
        );
        assert!(n.hazard.starts_with("Injuries: The shock"));
    }

    #[test]
    fn reads_the_list() {
        let list = r#"<?xml version="1.0"?><!-- About --><Safety-Gate>
          <weeklyReport><reference>Report-2026-50</reference><publicationDate>18/12/2026</publicationDate>
            <URL>https://ec.europa.eu/safety-gate-alerts/api/download/weeklyReport/detail/xml/10000336?language=en&amp;search=WEB_REPORT%7C:%7C10000336,</URL></weeklyReport>
          <weeklyReport><publicationDate>11/12/2026</publicationDate><URL>https://evil.example/detail/xml/42</URL></weeklyReport>
          <weeklyReport><publicationDate>bad</publicationDate><URL>no id here</URL></weeklyReport>
        </Safety-Gate>"#;
        let r = parse_list(list.as_bytes()).unwrap();
        assert_eq!(
            r,
            [
                Report {
                    id: "10000336".into(),
                    published: Some("2026-12-18".into())
                },
                // Only the id is taken; the host is never contacted.
                Report {
                    id: "42".into(),
                    published: Some("2026-12-11".into())
                }
            ]
        );
    }

    #[test]
    fn refuses_dtds_and_other_formats() {
        let xxe = r#"<?xml version="1.0"?><!DOCTYPE r [<!ENTITY x SYSTEM "file:///etc/passwd">]>
            <Safety-Gate><notifications><caseNumber>&x;</caseNumber></notifications></Safety-Gate>"#;
        assert!(parse_detail(xxe.as_bytes()).is_err());
        let bomb = r#"<?xml version="1.0"?><!DOCTYPE r [<!ENTITY a "aaaa"><!ENTITY b "&a;&a;&a;">]>
            <Safety-Gate>&b;</Safety-Gate>"#;
        assert!(parse_list(bomb.as_bytes()).is_err());
        assert!(parse_list(b"<html><body>Service unavailable</body></html>").is_err());
        assert!(parse_list(b"{\"json\": true}").is_err());
        assert!(parse_detail(&[0xff, 0xfe, 0x00]).is_err());
        assert!(
            parse_list(b"<Safety-Gate></Safety-Gate>")
                .unwrap()
                .is_empty()
        );
        assert_eq!(eu_date("31/02/2026"), None);
        assert_eq!(eu_date("18/12/2026").as_deref(), Some("2026-12-18"));
        assert_eq!(eu_date("2026"), None);
    }
}
