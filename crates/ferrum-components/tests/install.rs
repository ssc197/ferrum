use ferrum_components::hash::Sha256;
use ferrum_components::install::{install_from_path, InstallError};
use ferrum_components::manifest::Entry;
use ferrum_components::store::Store;
use std::fs;
use std::path::Path;

const V: &str = "1.2.3";

fn entry(id: &str, file: &str, data: &[u8]) -> Entry {
    let mut h = Sha256::new();
    h.update(data);
    Entry { id: id.into(), file: file.into(), size: data.len() as u64, sha256: h.finish() }
}

fn manifest() -> (Vec<Entry>, Vec<u8>, Vec<u8>) {
    let a = b"server bytes".to_vec();
    let b = b"font bytes!!!!".to_vec();
    (vec![entry("server-x86_64", "ferrum-server-x86_64", &a), entry("font-symbols", "symbols.ttf", &b)], a, b)
}

fn partial_empty(store: &Path) -> bool {
    match fs::read_dir(store.join(".partial")) {
        Ok(mut d) => d.next().is_none(),
        Err(_) => true,
    }
}

#[test]
fn folder_with_two_components_installs_both() {
    let (m, a, b) = manifest();
    let src = tempfile::tempdir().unwrap();
    let st = tempfile::tempdir().unwrap();
    fs::write(src.path().join("ferrum-server-x86_64"), &a).unwrap();
    fs::write(src.path().join("symbols.ttf"), &b).unwrap();
    let store = Store::new(st.path().join("components"));
    let out = install_from_path(src.path(), &m, V, &store).unwrap();
    assert_eq!(out.installed, vec!["server-x86_64".to_string(), "font-symbols".to_string()]);
    assert!(out.failed.is_empty());
    assert_eq!(fs::read(store.path_of(&m[0], V)).unwrap(), a);
    assert_eq!(fs::read(store.path_of(&m[1], V)).unwrap(), b);
}

#[test]
fn folder_file_with_a_wrong_hash_is_reported_and_the_other_installs() {
    let (m, a, _) = manifest();
    let src = tempfile::tempdir().unwrap();
    let st = tempfile::tempdir().unwrap();
    fs::write(src.path().join("ferrum-server-x86_64"), &a).unwrap();
    fs::write(src.path().join("symbols.ttf"), b"font bytes????").unwrap();
    let store = Store::new(st.path().join("components"));
    let out = install_from_path(src.path(), &m, V, &store).unwrap();
    assert_eq!(out.installed, vec!["server-x86_64".to_string()]);
    assert_eq!(out.failed.len(), 1);
    assert_eq!(out.failed[0].0, "symbols.ttf");
    assert!(matches!(out.failed[0].1, InstallError::Mismatch(_)));
    assert!(partial_empty(store.root()));
    assert!(!store.root().join("font-symbols").exists());
}

#[test]
fn oversize_file_in_a_folder_is_refused() {
    let (m, a, _) = manifest();
    let src = tempfile::tempdir().unwrap();
    let st = tempfile::tempdir().unwrap();
    let mut big = a.clone();
    big.extend_from_slice(&[0u8; 5000]);
    fs::write(src.path().join("ferrum-server-x86_64"), &big).unwrap();
    let store = Store::new(st.path().join("components"));
    let out = install_from_path(src.path(), &m, V, &store).unwrap();
    assert!(out.installed.is_empty());
    assert_eq!(out.failed.len(), 1);
    assert!(partial_empty(store.root()));
}

#[test]
fn single_file_is_matched_by_hash() {
    let (m, a, _) = manifest();
    let src = tempfile::tempdir().unwrap();
    let st = tempfile::tempdir().unwrap();
    let f = src.path().join("whatever.bin");
    fs::write(&f, &a).unwrap();
    let store = Store::new(st.path().join("components"));
    let out = install_from_path(&f, &m, V, &store).unwrap();
    assert_eq!(out.installed, vec!["server-x86_64".to_string()]);
    assert_eq!(fs::read(store.path_of(&m[0], V)).unwrap(), a);
    assert!(partial_empty(store.root()));
}

#[test]
fn unknown_file_is_not_a_component() {
    let (m, _, _) = manifest();
    let src = tempfile::tempdir().unwrap();
    let st = tempfile::tempdir().unwrap();
    let f = src.path().join("x");
    fs::write(&f, b"server bytez").unwrap(); // same size as the server, other bytes
    let store = Store::new(st.path().join("components"));
    assert_eq!(install_from_path(&f, &m, V, &store).unwrap_err(), InstallError::NotAComponent);
    assert!(partial_empty(store.root()));
}

#[test]
fn folder_without_components_says_so() {
    let (m, a, _) = manifest();
    let src = tempfile::tempdir().unwrap();
    let st = tempfile::tempdir().unwrap();
    fs::create_dir(src.path().join("sub")).unwrap();
    fs::write(src.path().join("sub").join("ferrum-server-x86_64"), &a).unwrap();
    let store = Store::new(st.path().join("components"));
    assert_eq!(install_from_path(src.path(), &m, V, &store).unwrap_err(), InstallError::NoComponents);
}

#[test]
fn store_root_with_missing_parents_is_created() {
    let (m, a, _) = manifest();
    let src = tempfile::tempdir().unwrap();
    let st = tempfile::tempdir().unwrap();
    fs::write(src.path().join("ferrum-server-x86_64"), &a).unwrap();
    let store = Store::new(st.path().join("a").join("b").join("components"));
    let out = install_from_path(src.path(), &m, V, &store).unwrap();
    assert_eq!(out.installed.len(), 1);
}

#[test]
fn messages_are_exact() {
    assert_eq!(InstallError::NotAComponent.message("1"), "This file is not a component of Ferrum 1.");
    assert_eq!(InstallError::NoComponents.message("1"), "This folder holds no component of Ferrum 1.");
    assert_eq!(InstallError::Mismatch("f".into()).message("1"), "f did not match the expected checksum. Nothing was installed.");
    assert_eq!(InstallError::Io("why".into()).message("1"), "Ferrum could not install the component: why. Nothing was installed.");
}

#[cfg(unix)]
#[test]
fn symlinked_source_file_is_refused() {
    use std::os::unix::fs::symlink;
    let (m, a, _) = manifest();
    let real = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let st = tempfile::tempdir().unwrap();
    fs::write(real.path().join("real.bin"), &a).unwrap();
    // inside a folder
    symlink(real.path().join("real.bin"), src.path().join("ferrum-server-x86_64")).unwrap();
    let store = Store::new(st.path().join("components"));
    let r = install_from_path(src.path(), &m, V, &store);
    match r {
        Ok(o) => {
            assert!(o.installed.is_empty());
            assert_eq!(o.failed.len(), 1);
            assert!(matches!(o.failed[0].1, InstallError::Io(_)));
        }
        Err(e) => assert!(matches!(e, InstallError::Io(_) | InstallError::NoComponents)),
    }
    assert!(!store.path_of(&m[0], V).exists());
    // a single file
    let link = src.path().join("link.bin");
    symlink(real.path().join("real.bin"), &link).unwrap();
    let r = install_from_path(&link, &m, V, &store);
    assert!(matches!(r, Err(InstallError::Io(_))), "{r:?}");
    assert!(!store.path_of(&m[0], V).exists());
    assert!(partial_empty(store.root()));
}
