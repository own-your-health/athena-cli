use std::cell::RefCell;

use super::*;

fn code(raw: &str) -> Result<Code, CliError> {
    Code::parse(&Secret::new(raw.to_string()))
}

#[test]
fn a_code_is_letters_and_digits() {
    for raw in ["EXAMPLECODE", "EXAM-PLEC-ODE", " EXAMPLECODE\n"] {
        assert_eq!(code(raw).unwrap().0.expose(), "EXAMPLECODE", "{raw:?}");
    }
    for raw in [
        "",
        "\n",
        "ABC",
        "EXAMPLE\"CODE",
        "EXAMPLE&x=1",
        "https://example.com/",
    ] {
        let e = code(raw).err().expect(raw);
        assert_eq!(e.exit_code(), 2);
        assert!(raw.trim().is_empty() || !e.to_string().contains(raw.trim()));
    }
}

#[cfg(unix)]
#[test]
fn the_redirect_is_the_owners_alone_and_goes() {
    use std::os::unix::fs::PermissionsExt;
    let redirect = Redirect::create().unwrap();
    redirect.write(&code("EXAMPLECODE").unwrap()).unwrap();
    let (dir, file) = (redirect.dir.clone(), redirect.file());
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!((mode(&dir), mode(&file)), (0o700, 0o600));
    assert!(!file.display().to_string().contains("EXAMPLECODE"));
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains(&format!("0;url={PAGE}?code=EXAMPLECODE&amp;src=statement")));
    drop(redirect);
    assert!(!dir.exists());
}

#[test]
fn a_browser_that_does_not_open_leaves_nothing() {
    let home = std::env::temp_dir().join(format!("athena-cli-open-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    let downloads = Downloads::watch(&home, Duration::from_millis(10)).unwrap();
    let given = RefCell::new(PathBuf::new());
    let opener = |file: &Path| {
        assert!(file.exists());
        *given.borrow_mut() = file.to_path_buf();
        Err(CliError::Other("no browser".into()))
    };
    let e = run(
        code("EXAMPLECODE").unwrap(),
        &opener,
        &downloads,
        Duration::from_secs(60),
        &mut |line| panic!("{line}"),
    )
    .unwrap_err();
    assert_eq!(e.to_string(), "no browser");
    assert!(!given.borrow().exists());
    std::fs::remove_dir_all(&home).unwrap();
}

#[cfg(unix)]
#[test]
fn what_a_killed_run_left_is_deleted() {
    let temp = std::env::temp_dir().join(format!("athena-cli-stale-{}", std::process::id()));
    let make = |name: &str, age: Duration| {
        let dir = temp.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("open.html"), "EXAMPLECODE").unwrap();
        let then = SystemTime::now() - age;
        std::fs::File::open(&dir)
            .unwrap()
            .set_modified(then)
            .unwrap();
        dir
    };
    let hour = Duration::from_secs(3600);
    let old = make("athena-quickpay-1-1", hour);
    let running = make("athena-quickpay-2-2", Duration::ZERO);
    let other = make("another-program", hour);
    clear_stale(&temp);
    assert_eq!(
        (old.exists(), running.exists(), other.exists()),
        (false, true, true)
    );
    std::fs::remove_dir_all(&temp).unwrap();
}
