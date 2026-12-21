use super::*;
use std::os::unix::fs::symlink;

#[test]
fn upgrade_owned_runtime_directory_only() -> Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path().join("frostlight");
    fs::create_dir(&dir)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755))?;
    let link = root.path().join("link");
    symlink(&dir, &link)?;
    assert!(setup_dir(&link).is_err());
    assert_eq!(dir.metadata()?.mode() & 0o777, 0o755);
    setup_dir(&dir)?;
    assert_eq!(dir.metadata()?.mode() & 0o777, 0o700);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o777))?;
    assert!(setup_dir(&dir).is_err());
    Ok(())
}

#[test]
fn socket_checks_reject_links_and_plain_files() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("s");
    let link = root.path().join("alias");
    let _listener = UnixListener::bind(&path)?;
    client::socket_file(&path)?;
    symlink(&path, &link)?;
    assert!(client::socket_file(&link).is_err());
    fs::remove_file(&path)?;
    fs::write(&path, b"")?;
    assert!(client::socket_file(&path).is_err());
    Ok(())
}

#[test]
fn local_requests_are_bounded_and_may_be_fragmented() -> Result<()> {
    let (mut writer, reader) = UnixStream::pair()?;
    let mut pending = Pending::new(reader)?;
    writer.write_all(br#"{"op":"sum"#)?;
    assert!(pending.read()?.is_none());
    writer.write_all(b"mary\"}\n")?;
    assert_eq!(pending.read()?.unwrap().op, "summary");

    for bad in [
        vec![b' '; 1025],
        b"{\"op\":\"summary\",\"extra\":0}\n".to_vec(),
    ] {
        let (mut writer, reader) = UnixStream::pair()?;
        let mut pending = Pending::new(reader)?;
        writer.write_all(&bad)?;
        drop(writer);
        while let Ok(request) = pending.read() {
            assert!(request.is_none());
        }
    }
    Ok(())
}

#[test]
fn only_read_only_metadata_can_enter_the_cache() {
    for op in ["catalog", "targets", "status"] {
        assert!(client::metadata(op));
    }
    for op in [
        "ping",
        "test",
        "preview 1 2",
        "mirror",
        "ensure",
        "wire2",
        "catalog\nstatus",
    ] {
        assert!(!client::metadata(op));
    }
}

#[test]
fn direct_and_resident_ssh_have_explicit_ownership() {
    use crate::connection::transport;
    for master in [true, false] {
        let cmd = transport("studio", Some(Path::new("/private/socket")), master);
        let args = cmd
            .get_args()
            .map(|a| a.to_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(&args[..2], &["-S", "/private/socket"]);
        assert!(args.contains(&if master {
            "-oControlMaster=yes"
        } else {
            "-oControlMaster=no"
        }));
        for option in [
            "-oControlPersist=no",
            "-oForkAfterAuthentication=no",
            "-oStrictHostKeyChecking=yes",
            "-oBatchMode=yes",
            "-oForwardAgent=no",
            "-oClearAllForwardings=yes",
        ] {
            assert!(args.contains(&option));
        }
    }
}
