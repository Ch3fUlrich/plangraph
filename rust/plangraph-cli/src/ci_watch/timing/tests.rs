use super::*;
use std::io::Write;

struct Fixture {
    attempt: u64,
    downloads: usize,
}

const HEAD: &str = "0123456789012345678901234567890123456789";

impl Github for Fixture {
    fn pages(&mut self, _: &str, _: Option<&str>) -> Result<Vec<Value>> {
        unreachable!()
    }
    fn page(&mut self, _: &str, _: Option<&str>) -> Result<Vec<Value>> {
        unreachable!()
    }
    fn log(&mut self, _: u64) -> Result<String> {
        unreachable!()
    }
    fn rerun(&mut self, _: u64) -> Result<()> {
        unreachable!()
    }
    fn flake_artifacts(&mut self, run: u64) -> Result<Vec<Value>> {
        assert_eq!(run, 123);
        Ok(vec![json!({"name":"test-timing-2-1","id":42})])
    }
    fn flake_archive(&mut self, artifact: u64) -> Result<Vec<u8>> {
        assert_eq!(artifact, 42);
        self.downloads += 1;
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file(REPORT, zip::write::SimpleFileOptions::default())
            .unwrap();
        write!(
            zip,
            "{}",
            json!({
                "run": 123, "attempt": self.attempt, "head": HEAD,
                "timing": {"status":"measured", "test_count":8,
                           "slow":[{"name":"package::long", "elapsed_secs":127, "limit_secs":180}]}
            })
        )
        .unwrap();
        Ok(zip.finish().unwrap().into_inner())
    }
}

#[test]
fn only_the_matching_green_run_is_filed_once() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("ci-watch");
    fs::create_dir(&dir).unwrap();
    let repo = "example/repo";
    let origin = json!({"full_name":repo,"id":10});
    let mut run = json!({"conclusion":"failure","id":123,"run_attempt":2,
        "head_sha":HEAD,"head_repository":origin,"repository":origin});
    let mut gh = Fixture {
        attempt: 1,
        downloads: 0,
    };
    observe(&mut gh, repo, &dir, &run).unwrap();
    assert_eq!(gh.downloads, 0);
    run["conclusion"] = json!("success");
    assert!(observe(&mut gh, repo, &dir, &run).is_err());
    gh.attempt = 2;
    observe(&mut gh, repo, &dir, &run).unwrap();
    observe(&mut gh, repo, &dir, &run).unwrap();
    assert_eq!(gh.downloads, 2);
    let inbox = temp.path().join("oversight/inbox/overseer/open");
    let mut found = fs::read_dir(inbox).unwrap();
    let content = fs::read_to_string(found.next().unwrap().unwrap().path()).unwrap();
    assert!(content.contains("package::long"));
    assert!(found.next().is_none());
}
