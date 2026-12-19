//! Read complete Artificial Analysis V2 snapshots before opening a write transaction.
use serde::Deserialize;
use serde_json::{Number, Value};
use std::time::Duration;

#[derive(Deserialize)]
pub(super) struct Snapshot {
    pub tier: Option<String>,
    pub intelligence_index_version: Option<Number>,
    pub data: Vec<Value>,
}

#[derive(Deserialize)]
struct Page {
    tier: String,
    intelligence_index_version: Number,
    pagination: Pagination,
    data: Vec<Value>,
}

#[derive(Deserialize)]
struct Pagination {
    page: u64,
    has_more: bool,
}

/// Read one page. Only the initial paid-endpoint request may treat 403 as a tier restriction.
fn request(
    agent: &ureq::Agent,
    endpoint: &str,
    key: &str,
    page: u64,
    allow_free_fallback: bool,
) -> Result<Option<Page>, String> {
    let mut response = match agent
        .get(endpoint)
        .query("page", page.to_string())
        .header("x-api-key", key)
        .call()
    {
        Ok(response) => response,
        Err(ureq::Error::StatusCode(403)) if allow_free_fallback => return Ok(None),
        Err(ureq::Error::StatusCode(status)) => {
            return Err(format!(
                "benchmark source page {page} returned HTTP {status}"
            ));
        }
        Err(_) => return Err(format!("benchmark source page {page} request failed")),
    };
    let result: Page = response
        .body_mut()
        .with_config()
        .limit(64 * 1024 * 1024)
        .read_json()
        .map_err(|_| format!("invalid benchmark source response on page {page}"))?;
    if result.pagination.page != page {
        return Err(format!(
            "benchmark source returned page {} for page {page}",
            result.pagination.page
        ));
    }
    Ok(Some(result))
}

const MAX_PAGES: u64 = 100;

/// Return the complete model list and the endpoint that supplied it.
pub(super) fn fetch(endpoint: &str, key: &str) -> Result<(Snapshot, String), String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(60)))
        .build()
        .into();
    let mut endpoint = endpoint.trim_end_matches('/').to_owned();
    let page = if let Some(first) = request(&agent, &endpoint, key, 1, true)? {
        first
    } else {
        endpoint.push_str("/free");
        required_page(&agent, &endpoint, key, 1)?
    };
    let model_list = collect(page, |page| required_page(&agent, &endpoint, key, page))?;
    Ok((model_list, endpoint))
}

/// Consume same-generation pages up to the request budget.
fn collect(
    mut page: Page,
    mut next: impl FnMut(u64) -> Result<Page, String>,
) -> Result<Snapshot, String> {
    let tier = page.tier.clone();
    let version = page.intelligence_index_version.clone();
    let mut data = Vec::new();
    loop {
        if page.tier != tier || page.intelligence_index_version != version {
            return Err(format!(
                "benchmark source tier or index version changed on page {}",
                page.pagination.page
            ));
        }
        data.append(&mut page.data);
        if !page.pagination.has_more {
            break;
        }
        if page.pagination.page >= MAX_PAGES {
            return Err(format!("benchmark source exceeded {MAX_PAGES} pages"));
        }
        page = next(page.pagination.page + 1)?;
    }
    Ok(Snapshot {
        tier: Some(tier),
        intelligence_index_version: Some(version),
        data,
    })
}

/// Read a page after the endpoint has been selected.
fn required_page(
    agent: &ureq::Agent,
    endpoint: &str,
    key: &str,
    page: u64,
) -> Result<Page, String> {
    request(agent, endpoint, key, page, false)?
        .ok_or_else(|| format!("benchmark source page {page} did not return model data"))
}

/// A source that always advertises another page fails without an extra request.
#[test]
fn pagination_refuses_an_endless_source() {
    let page = |page| Page {
        tier: "free".into(),
        intelligence_index_version: 1.into(),
        data: vec![],
        pagination: Pagination {
            page,
            has_more: true,
        },
    };
    let mut requests = 1;
    let result = collect(page(1), |index| {
        requests += 1;
        Ok(page(index))
    });
    assert_eq!(requests, MAX_PAGES);
    assert!(result.err().unwrap().contains("exceeded"));
}
