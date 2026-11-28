use socpulse::{discover, plan, Plan};
use std::{fs, path::PathBuf, time::{SystemTime, UNIX_EPOCH}};
struct Fixture(PathBuf);
impl Drop for Fixture { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }
#[test]
fn discovers_and_plans_without_mutating_nodes() {
    let root = std::env::temp_dir().join(format!("socpulse-{}-{}", std::process::id(), SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()));
    fs::create_dir(&root).unwrap();
    let fixture = Fixture(root);
    let p = fixture.0.join("policy4");
    fs::create_dir(&p).unwrap();
    for (name, value) in [("cpuinfo_min_freq", "300"), ("cpuinfo_max_freq", "2000"), ("scaling_min_freq", "500"), ("scaling_max_freq", "1500"), ("scaling_available_frequencies", "1500 500 800 800 1200 2000")] {
        fs::write(p.join(name), value).unwrap();
    }
    let policies = discover(&fixture.0).unwrap();
    assert_eq!(policies[0].id, 4);
    assert_eq!(plan(&policies[0], 55), Plan::Cap(800));
    assert_eq!(fs::read_to_string(p.join("scaling_max_freq")).unwrap(), "1500");
}
