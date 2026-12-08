use super::*;

#[test]
fn legacy_descriptors_refuse_wrapper_edit_and_restore_without_touching_original() {
    let _env = crate::storage::lock_test_env();
    let (_home, work) = fixture();
    let path = fs::canonicalize(work.path())
        .unwrap()
        .join("legacy-owner.txt");
    fs::write(&path, b"original").unwrap();
    jcode_sys::windows::set_owner_only_acl(&path, 0).unwrap();
    let dir = directory("win-legacy-owner").unwrap();
    let actual = state(&dir, &path).unwrap();
    let descriptor = read_security_descriptor(&path).unwrap();
    let mut ownerless = descriptor.clone();
    ownerless[4..8].fill(0);
    for invalid in [Vec::new(), ownerless] {
        assert!(write_security_descriptor(&path, &invalid).is_err());
        let desired = FileState {
            blob: Some(store_blob(&dir, b"replacement").unwrap()),
            mode: actual.mode,
            metadata: Some(FileMetadata {
                security_descriptor: invalid,
            }),
        };
        for reverse in [false, true] {
            let (before, after) = if reverse {
                (desired.clone(), actual.clone())
            } else {
                (actual.clone(), desired.clone())
            };
            assert!(
                apply(
                    &dir,
                    &Change {
                        path: path.clone(),
                        before,
                        after
                    },
                    reverse
                )
                .is_err()
            );
            assert_eq!(fs::read(&path).unwrap(), b"original");
            assert_eq!(read_security_descriptor(&path).unwrap(), descriptor);
            assert_eq!(fs::read_dir(work.path()).unwrap().count(), 1);
        }
    }
}

#[test]
fn foreign_owner_is_preserved_or_replacement_is_refused_before_publish() {
    let _env = crate::storage::lock_test_env();
    let (_home, work) = fixture();
    let path = fs::canonicalize(work.path())
        .unwrap()
        .join("foreign-owner.txt");
    fs::write(&path, b"original").unwrap();
    jcode_sys::windows::set_owner_only_acl(&path, 0).unwrap();
    let dir = directory("win-foreign-owner").unwrap();
    let before = state(&dir, &path).unwrap();
    let original = read_security_descriptor(&path).unwrap();
    let mut foreign = original.clone();
    foreign.resize(foreign.len().next_multiple_of(4), 0);
    let owner_offset = foreign.len();
    // A valid synthetic account SID outside the test token. Native Windows must
    // either preserve it with existing authority or refuse; no privileges are enabled.
    let sid = [
        1, 5, 0, 0, 0, 0, 0, 5, 21, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 254, 255, 255, 255,
    ];
    foreign.extend_from_slice(&sid);
    foreign[4..8].copy_from_slice(&(owner_offset as u32).to_le_bytes());
    let change = Change {
        path: path.clone(),
        before,
        after: FileState {
            blob: Some(store_blob(&dir, b"replacement").unwrap()),
            mode: Some(0),
            metadata: Some(FileMetadata {
                security_descriptor: foreign,
            }),
        },
    };
    match apply(&dir, &change, false) {
        Ok(()) => {
            let captured = read_security_descriptor(&path).unwrap();
            let offset = u32::from_le_bytes(captured[4..8].try_into().unwrap()) as usize;
            assert_eq!(&captured[offset..offset + sid.len()], &sid);
            assert_eq!(fs::read(&path).unwrap(), b"replacement");
            let cp = checkpoint("win-foreign-owner", 0, "edit foreign-owned file").unwrap();
            mutate("win-foreign-owner", &path, Some(b"edited")).unwrap();
            assert_eq!(read_security_descriptor(&path).unwrap(), captured);
            restore("win-foreign-owner", &cp.id).unwrap();
            assert_eq!(fs::read(&path).unwrap(), b"replacement");
            assert_eq!(read_security_descriptor(&path).unwrap(), captured);
            let rollback = Change {
                path: path.clone(),
                before: change.before,
                after: state(&dir, &path).unwrap(),
            };
            apply(&dir, &rollback, true).unwrap();
        }
        Err(error) => {
            let native = error.root_cause().downcast_ref::<std::io::Error>().unwrap();
            assert!(
                matches!(native.raw_os_error(), Some(5 | 1307 | 1314)),
                "{error:#}"
            );
        }
    }
    assert_eq!(fs::read(&path).unwrap(), b"original");
    assert_eq!(read_security_descriptor(&path).unwrap(), original);
    assert_eq!(fs::read_dir(work.path()).unwrap().count(), 1);
}
