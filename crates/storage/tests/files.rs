//! The same rules for a folder and for a real S3 service.
//!
//! The S3 part runs when `TEST_FILES_ENDPOINT` is set (see
//! `scripts/with-files.sh`); `TEST_NEEDS_FILES=1` makes a missing one an error.

use bytes::Bytes;
use sha2::{Digest as _, Sha256};
use silicon_apps_storage::files::{
    FileError, FileInfo, Files, PACKAGE_TYPE, media_key, package_key,
};
use std::path::Path;

fn hash(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}
/// Different bytes in every run, so an S3 service that is used twice does not matter.
fn fresh(size: usize) -> Bytes {
    let mut bytes = uuid::Uuid::new_v4().as_bytes().to_vec();
    bytes.extend((0..size).map(|n| (n % 251) as u8));
    bytes.into()
}
async fn read(files: &Files, key: &str) -> (FileInfo, Vec<u8>) {
    let open = files.open(key).await.unwrap().expect("the file is there");
    (open.info, open.body.collect().await.unwrap().to_vec())
}
async fn s3() -> Option<Files> {
    let Ok(endpoint) = std::env::var("TEST_FILES_ENDPOINT") else {
        assert!(
            std::env::var("TEST_NEEDS_FILES").is_err(),
            "TEST_FILES_ENDPOINT is missing"
        );
        eprintln!("skipped: TEST_FILES_ENDPOINT is not set");
        return None;
    };
    let files = Files::s3("silicon-apps-test", Some(&endpoint)).await;
    if let Files::S3 { client, bucket } = &files {
        let _ = client.create_bucket().bucket(bucket).send().await;
    }
    Some(files)
}

/// Everything the server and `move-data` rely on. `one_wins`: Amazon's S3 and a
/// folder let one of several different files win that arrive at the same moment
/// under one name. The S3 service of the tests looks first and writes later, so
/// there several can win. Real names hold the SHA-256, so this cannot happen.
async fn rules(files: &Files, scratch: &Path, one_wins: bool) {
    let bytes = fresh(100_000);
    let sha256 = hash(&bytes);
    let key = package_key(&sha256);
    assert!(files.info(&key).await.unwrap().is_none());
    assert!(files.open(&key).await.unwrap().is_none());

    files.save(&key, bytes.clone(), PACKAGE_TYPE).await.unwrap();
    let expected = FileInfo {
        size: bytes.len() as u64,
        sha256: sha256.clone(),
        content_type: PACKAGE_TYPE.into(),
    };
    assert_eq!(files.info(&key).await.unwrap(), Some(expected.clone()));
    assert_eq!(read(files, &key).await, (expected.clone(), bytes.to_vec()));

    // The same again is fine, also from a file.
    files.save(&key, bytes.clone(), PACKAGE_TYPE).await.unwrap();
    let path = scratch.join("source");
    std::fs::write(&path, &bytes).unwrap();
    files
        .save_file(&key, &path, expected.clone())
        .await
        .unwrap();

    // Other bytes or another type are refused, and nothing changes.
    let other = files.save(&key, fresh(100_000), PACKAGE_TYPE).await;
    assert!(matches!(other, Err(FileError::Different(k)) if k == key));
    let other = files.save(&key, bytes.clone(), "image/png").await;
    assert!(matches!(other, Err(FileError::Different(k)) if k == key));
    assert_eq!(read(files, &key).await, (expected, bytes.to_vec()));

    // The storage checks the SHA-256 itself.
    let key = package_key(&hash(b"something else"));
    let wrong = FileInfo {
        size: bytes.len() as u64,
        sha256: hash(b"something else"),
        content_type: PACKAGE_TYPE.into(),
    };
    let refused = files.save_file(&key, &path, wrong).await;
    assert!(matches!(refused, Err(FileError::Storage(_))), "{refused:?}");
    assert!(files.info(&key).await.unwrap().is_none());

    // A large file from the disk, and a file under two apps with two types.
    let large = fresh(30 * 1024 * 1024);
    std::fs::write(&path, &large).unwrap();
    let info = FileInfo {
        size: large.len() as u64,
        sha256: hash(&large),
        content_type: PACKAGE_TYPE.into(),
    };
    let key = package_key(&info.sha256);
    files.save_file(&key, &path, info.clone()).await.unwrap();
    assert_eq!(read(files, &key).await, (info, large.to_vec()));
    for (app, kind) in [("first_app", "image/png"), ("second-app", "video/mp4")] {
        let key = media_key(app, &sha256);
        files.save(&key, bytes.clone(), kind).await.unwrap();
        assert_eq!(read(files, &key).await.0.content_type, kind);
    }

    // Many at once: the same bytes all succeed; of different ones, one wins.
    let same = fresh(50_000);
    let key = package_key(&hash(&same));
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..12 {
        let (files, key, same) = (files.clone(), key.clone(), same.clone());
        tasks.spawn(async move { files.save(&key, same, PACKAGE_TYPE).await });
    }
    for result in tasks.join_all().await {
        result.unwrap();
    }
    assert_eq!(read(files, &key).await.1, same);
    let key = media_key("race", &uuid::Uuid::new_v4().simple().to_string());
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..12 {
        let (files, key) = (files.clone(), key.clone());
        tasks.spawn(async move {
            let bytes = fresh(50_000);
            files
                .save(&key, bytes.clone(), "image/gif")
                .await
                .map(|()| bytes)
        });
    }
    let results = tasks.join_all().await;
    let won: Vec<_> = results.iter().filter_map(|r| r.as_ref().ok()).collect();
    assert!(won.len() == 1 || !one_wins && !won.is_empty());
    assert!(won.contains(&&Bytes::from(read(files, &key).await.1)));
    assert!(
        results
            .iter()
            .filter_map(|r| r.as_ref().err())
            .all(|e| matches!(e, FileError::Different(_)))
    );

    // Empty files work, unsafe names never do.
    let key = package_key(&uuid::Uuid::new_v4().simple().to_string());
    files.save(&key, Bytes::new(), PACKAGE_TYPE).await.unwrap();
    assert_eq!(read(files, &key).await.1, b"");
    for key in [
        "",
        "/x",
        "x/",
        "a//b",
        "..",
        "../x",
        "a/../../x",
        ".x",
        "a/.x",
        "a\\b",
        "a b",
        "ä",
        "a\0b",
        "a/x.mime",
    ] {
        let refused = files.save(key, bytes.clone(), PACKAGE_TYPE).await;
        assert!(matches!(refused, Err(FileError::Storage(_))), "{key:?}");
    }
    for kind in ["", " image/png", "image/png\n", "bild/ä"] {
        assert!(
            files
                .save("packages/type", bytes.clone(), kind)
                .await
                .is_err()
        );
    }
    assert!(files.info("packages/type").await.unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_follows_the_rules() {
    let (folder, scratch) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let files = Files::Folder(folder.path().join("files"));
    rules(&files, scratch.path(), true).await;
    for key in ["../source", "", "packages", "packages/none/none"] {
        assert!(files.info(key).await.unwrap().is_none(), "{key:?}");
    }
    let left: Vec<_> = walk(folder.path())
        .into_iter()
        .filter(|name| name.ends_with(".tmp"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn s3_follows_the_rules() {
    let scratch = tempfile::tempdir().unwrap();
    if let Some(files) = s3().await {
        rules(&files, scratch.path(), false).await;
    }
}

#[tokio::test]
async fn a_crash_in_a_folder_leaves_nothing_half_done() {
    let folder = tempfile::tempdir().unwrap();
    let files = Files::Folder(folder.path().into());
    let packages = folder.path().join("packages");
    std::fs::create_dir(&packages).unwrap();
    // Stopped while writing, and stopped between the type and the file.
    std::fs::write(packages.join(".half.tmp"), b"hal").unwrap();
    std::fs::write(packages.join("abc.mime"), b"image/png").unwrap();
    assert!(files.info("packages/abc").await.unwrap().is_none());
    assert!(files.info("packages/.half.tmp").await.unwrap().is_none());
    files
        .save("packages/abc", Bytes::from_static(b"whole"), "image/gif")
        .await
        .unwrap();
    let info = files.info("packages/abc").await.unwrap().unwrap();
    assert_eq!((info.size, info.content_type.as_str()), (5, "image/gif"));
    // A file whose type is gone is an error, never a guess.
    std::fs::remove_file(packages.join("abc.mime")).unwrap();
    assert!(files.info("packages/abc").await.is_err());
}

#[tokio::test]
async fn settings_choose_one_storage() {
    let with = |settings: &'static [(&str, &str)]| async move {
        Files::from_settings(|name| {
            let found = settings.iter().find(|(n, _)| *n == name);
            found.map(|(_, value)| (*value).to_owned())
        })
        .await
    };
    assert!(with(&[]).await.is_err());
    assert!(with(&[("APPS_FILES_BUCKET", " ")]).await.is_err());
    assert!(
        with(&[("APPS_FILES_BUCKET", "a"), ("APPS_FILES_DIR", "b")])
            .await
            .is_err()
    );
    assert!(matches!(
        with(&[("APPS_FILES_DIR", "b"), ("APPS_FILES_BUCKET", "")]).await,
        Ok(Files::Folder(p)) if p == Path::new("b")
    ));
}

fn walk(folder: &Path) -> Vec<String> {
    let mut names = vec![];
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            names.extend(walk(&path));
        } else {
            names.push(path.display().to_string());
        }
    }
    names
}
