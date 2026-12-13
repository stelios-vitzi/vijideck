use super::{
    data::{Draft, full_text, kind_name, preview, reg_line},
    search::{Match, Scope, Search},
    *,
};
use windows_sys::Win32::System::Registry::{
    REG_BINARY, REG_DWORD, REG_EXPAND_SZ, REG_MULTI_SZ, REG_QWORD, REG_SZ,
};

/// A disposable key of the current user and a folder for files.
struct Fixture {
    key: Location,
    folder: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let id = format!("VijiDeck editor fixture {name} {}", std::process::id());
        let parent = Location::parse(r"HKCU\Software").unwrap();
        let fixture = Self {
            key: parent.child(&id),
            folder: std::env::temp_dir().join(&id),
        };
        fs::create_dir_all(&fixture.folder).unwrap();
        fixture.apply(Change::CreateKey { parent, name: id });
        fixture
    }

    fn apply(&self, change: Change) -> Done {
        self.try_apply(change).unwrap()
    }

    fn try_apply(&self, change: Change) -> Result<Done, String> {
        apply_in(&self.folder, change)
    }

    fn add_key(&self, parent: &Location, name: &str) -> Location {
        let (parent, name) = (parent.clone(), name.to_owned());
        self.apply(Change::CreateKey { parent, name }).key
    }

    fn set(&self, key: &Location, after: Value) -> Done {
        let key = key.clone();
        self.apply(Change::SetValue {
            before: contents(&key)
                .unwrap()
                .values
                .into_iter()
                .find(|value| value.name == after.name),
            key,
            after,
        })
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let parent = self.key.parent().unwrap();
        let parent = parent.open(KEY_READ | KEY_WRITE).unwrap();
        parent.delete_subkey(self.key.name()).ok();
        fs::remove_dir_all(&self.folder).ok();
    }
}

fn value(name: &str, kind: u32, data: &[u8]) -> Value {
    Value {
        name: name.into(),
        kind,
        data: data.into(),
    }
}

fn text(name: &str, text: &str) -> Value {
    let data = Draft::Text(text.into()).encode().unwrap();
    value(name, REG_SZ, &data)
}

fn names(key: &Location) -> Vec<String> {
    let children = children(key).unwrap().into_iter();
    children.map(|child| child.name).collect()
}

fn samples() -> Vec<Value> {
    let list = Draft::Lines("one\ntwo".into()).encode().unwrap();
    vec![
        text("", "the default"),
        text("a", "plain"),
        text("quotes", r#"C:\a "b" \"#),
        value("dword", REG_DWORD, &[0x2a, 0, 0, 0]),
        value("short dword", REG_DWORD, &[1]),
        value("qword", REG_QWORD, &[1, 2, 3, 4, 5, 6, 7, 8]),
        value("list", REG_MULTI_SZ, &list),
        value("bytes", REG_BINARY, &[0, 255, 16]),
        value("no bytes", REG_BINARY, &[]),
        value("odd text", REG_SZ, &[65, 0, 66]),
        value("no end", REG_SZ, &[65, 0]),
        value("two lines", REG_SZ, &text("", "a\r\nb").data),
        value("unknown", 0x1234, &[1, 2]),
        text("back\\slash \"q\" ελληνικά", "日本"),
    ]
}

#[test]
fn reads_locations_in_every_common_spelling() {
    let parse = |text| Location::parse(text).map(|key| key.to_string());
    let expected = Some(r"HKEY_LOCAL_MACHINE\SOFTWARE\a b".to_owned());
    for text in [
        r"HKEY_LOCAL_MACHINE\SOFTWARE\a b",
        r"Computer\HKEY_LOCAL_MACHINE\SOFTWARE\a b\",
        r"hklm:\SOFTWARE\a b",
        r#" "HKLM\\SOFTWARE\\a b" "#,
    ] {
        assert_eq!(parse(text), expected, "{text}");
    }
    assert_eq!(parse("HKCR"), Some("HKEY_CLASSES_ROOT".into()));
    for text in ["", "Computer", r"C:\Windows", r"SOFTWARE\a"] {
        assert_eq!(parse(text), None, "{text}");
    }
    let root = Location::from(Root::User);
    assert_eq!(root.parent(), None);
    assert_eq!(root.child("a").parent(), Some(root.clone()));
    assert_eq!(root.child("a").child("b").name(), "b");
}

#[test]
fn drafts_keep_the_data_and_refuse_what_does_not_fit() {
    for value in samples() {
        // A missing terminator is added when the text changes.
        if value.name != "no end" {
            let data = Draft::new(&value).unwrap().encode();
            assert_eq!(data.as_ref(), Ok(&value.data), "{}", value.name);
        }
    }
    assert!(matches!(
        Draft::new(&value("", REG_SZ, &[65, 0, 0, 0, 66, 0, 0, 0])),
        Some(Draft::Bytes(_))
    ));
    assert_eq!(Draft::new(&value("", REG_BINARY, &[0; 20_000])), None);

    let number = |text: &str, hex, wide| Draft::Number {
        text: text.into(),
        hex,
        wide,
    };
    assert_eq!(number("0xFF", true, false).encode(), Ok(vec![255, 0, 0, 0]));
    for bad in ["", "-1", "+1", "x", "100000000"] {
        assert!(number(bad, true, false).encode().is_err(), "{bad}");
    }
    assert!(number("ff", false, true).encode().is_err());
    let mut draft = number("ff", true, true);
    draft.set_hex(false);
    assert_eq!(draft, number("255", false, true));
    assert!(Draft::Bytes("0".into()).encode().is_err());
    assert!(Draft::Bytes("0g".into()).encode().is_err());
    assert_eq!(
        Draft::Bytes("0A,ff\n01".into()).encode(),
        Ok(vec![10, 255, 1])
    );
}

#[test]
fn describes_data_in_one_line() {
    let shown = |kind, data: &[u8]| preview(&value("", kind, data));
    assert_eq!(shown(REG_DWORD, &[0x2a, 0, 0, 0]), "0x0000002a (42)");
    assert_eq!(shown(REG_BINARY, &[0, 255]), "00 ff");
    assert_eq!(shown(REG_BINARY, &[]), "(empty)");
    let long = shown(REG_BINARY, &[7; 5000]);
    assert!(long.ends_with('…') && long.chars().count() == 201);
    assert_eq!(preview(&text("", "a\r\nb")), "a  b");
    let list = Draft::Lines("one\n\ntwo\n".into()).encode().unwrap();
    assert_eq!(full_text(&value("", REG_MULTI_SZ, &list)), "one | two");
    assert_eq!(kind_name(REG_EXPAND_SZ), "REG_EXPAND_SZ");
    assert_eq!(kind_name(0x1234), "Type 0x1234");
}

#[test]
fn changes_values_and_undoes_every_step() {
    let fixture = Fixture::new("values");
    let key = fixture.key.clone();
    let current = || contents(&key).unwrap().values;

    let created = fixture.set(&key, text("Name", "one"));
    assert_eq!(current(), [text("Name", "one")]);
    let changed = fixture.set(&key, text("Name", "two"));
    let rename = |name: &str, new: &str| Change::RenameValue {
        key: key.clone(),
        value: text(name, "two"),
        name: new.into(),
    };
    let recased = fixture.apply(rename("Name", "NAME"));
    assert_eq!(current(), [text("NAME", "two")]);
    let renamed = fixture.apply(rename("NAME", "Other"));
    assert_eq!(current(), [text("Other", "two")]);
    let deleted = fixture.apply(Change::DeleteValue {
        key: key.clone(),
        value: text("Other", "two"),
    });
    assert!(current().is_empty());

    for (done, expected) in [
        (deleted, Some(text("Other", "two"))),
        (renamed, Some(text("NAME", "two"))),
        (recased, Some(text("Name", "two"))),
        (changed, Some(text("Name", "one"))),
        (created, None),
    ] {
        fixture.apply(done.undo.unwrap());
        assert_eq!(current(), Vec::from_iter(expected));
    }
}

#[test]
fn leaves_values_alone_that_changed_or_are_taken() {
    let fixture = Fixture::new("conflicts");
    let key = fixture.key.clone();
    fixture.set(&key, text("a", "new"));
    fixture.set(&key, text("b", "b"));
    let seen = text("a", "old");
    for change in [
        Change::SetValue {
            key: key.clone(),
            before: Some(seen.clone()),
            after: text("a", "mine"),
        },
        Change::SetValue {
            key: key.clone(),
            before: None,
            after: text("A", "mine"),
        },
        Change::SetValue {
            key: key.clone(),
            before: Some(text("gone", "x")),
            after: text("gone", "mine"),
        },
        Change::DeleteValue {
            key: key.clone(),
            value: seen,
        },
        Change::RenameValue {
            key: key.clone(),
            value: text("a", "new"),
            name: "b".into(),
        },
        Change::SetValue {
            key: key.clone(),
            before: None,
            after: text("cut\0here", "x"),
        },
    ] {
        assert!(fixture.try_apply(change.clone()).is_err(), "{change:?}");
    }
    assert_eq!(
        contents(&key).unwrap().values,
        [text("a", "new"), text("b", "b")]
    );
}

#[test]
fn deleted_keys_are_backed_up_and_come_back_complete() {
    let fixture = Fixture::new("keys");
    let key = fixture.add_key(&fixture.key, "parent");
    let child = fixture.add_key(&fixture.add_key(&key, "middle"), "child");
    for value in samples() {
        fixture.set(&child, value);
    }
    let before = Tree::read(&key).unwrap();

    let done = fixture.apply(Change::DeleteKey(key.clone()));
    assert_eq!(done.key, fixture.key);
    assert!(names(&fixture.key).is_empty());
    let undo = done.undo.unwrap();
    fixture.apply(undo.clone());
    assert_eq!(Tree::read(&key).unwrap(), before);
    assert!(fixture.try_apply(undo).is_err(), "the key exists again");

    let mut files = fs::read_dir(&fixture.folder).unwrap();
    let backup = fs::read(files.next().unwrap().unwrap().path()).unwrap();
    let exported = fixture.folder.join("exported.reg");
    assert_eq!(export(&key, &exported), Ok(0));
    assert_eq!(backup, fs::read(exported).unwrap());
}

#[test]
fn renames_keys_and_refuses_bad_names() {
    let fixture = Fixture::new("names");
    let key = fixture.add_key(&fixture.key, "a");
    fixture.add_key(&key, "inside");
    fixture.add_key(&fixture.key, "taken");
    let rename = |name: &str| Change::RenameKey {
        key: key.clone(),
        name: name.into(),
    };
    for name in ["taken", "TAKEN", "", r"b\c", "b\0c", &"x".repeat(256)] {
        assert!(fixture.try_apply(rename(name)).is_err(), "{name}");
        let create = Change::CreateKey {
            parent: fixture.key.clone(),
            name: name.into(),
        };
        assert!(fixture.try_apply(create).is_err(), "{name}");
    }
    let done = fixture.apply(rename("b"));
    assert_eq!(names(&fixture.key), ["b", "taken"]);
    assert_eq!(names(&done.key), ["inside"]);
    fixture.apply(done.undo.unwrap());
    assert_eq!(names(&fixture.key), ["a", "taken"]);
}

#[test]
fn never_changes_the_keys_that_windows_needs() {
    let folder = std::env::temp_dir();
    for key in ["HKCU", "HKCR", "HKLM", r"HKLM\SOFTWARE", r"HKU\.DEFAULT"] {
        let key = Location::parse(key).unwrap();
        let name = "VijiDeck fixture".into();
        assert!(apply_in(&folder, Change::DeleteKey(key.clone())).is_err());
        assert!(apply_in(&folder, Change::RenameKey { key, name }).is_err());
    }
}

#[test]
fn works_on_the_real_place_behind_classes() {
    let parent = Location::parse(r"HKCU\SOFTWARE\Classes").unwrap();
    let name = format!("VijiDeck.Fixture.{}", std::process::id());
    let folder = std::env::temp_dir().join(&name);
    let create = Change::CreateKey {
        parent: parent.clone(),
        name: name.clone(),
    };
    let real = apply_in(&folder, create).unwrap().key;
    let merged = Location::from(Root::Classes).child(&name);
    let actual = merged.actual();
    let deleted = apply_in(&folder, Change::DeleteKey(merged.clone()));
    let gone = real.is_missing();
    parent
        .open(KEY_READ | KEY_WRITE)
        .unwrap()
        .delete_subkey(&name)
        .ok();
    fs::remove_dir_all(&folder).ok();
    assert_eq!(actual, real);
    assert_eq!(deleted.unwrap().key, Root::Classes.into());
    assert!(gone);
}

#[test]
fn reveals_a_key_or_the_nearest_one_above_it() {
    let fixture = Fixture::new("reveal");
    let child = fixture.add_key(&fixture.key, "Child");
    fixture.set(&child, text("a", "b"));
    let reveal_path = |path: String| reveal(&Location::parse(&path).unwrap());

    let found = reveal_path(child.to_string().to_lowercase());
    assert_eq!(found.key, child);
    assert!(!found.missing);
    let contents = found.contents.unwrap();
    assert!(contents.writable && contents.values == [text("a", "b")]);
    assert_eq!(found.levels.len(), 4);
    let (location, children) = &found.levels[2];
    assert_eq!(location, &fixture.key);
    let expected = Child {
        name: "Child".into(),
        has_children: false,
    };
    assert_eq!(children.as_ref().unwrap(), &[expected]);

    let found = reveal_path(format!(r"{child}\missing\deeper"));
    assert!(found.missing);
    assert_eq!(found.key, child);
}

#[test]
fn searches_names_and_data_below_a_key() {
    let fixture = Fixture::new("search");
    let key = fixture.add_key(&fixture.key, "has NEEDLE");
    fixture.set(&key, text("needle name", "x"));
    fixture.set(&key, text("other", "the Needle"));
    fixture.set(&fixture.key, value("n", REG_DWORD, &[0x2a, 0, 0, 0]));
    let find = |text: &str, scope| {
        let search = Search::start(fixture.key.clone(), text, scope);
        let mut matches: Vec<Match> = Vec::new();
        loop {
            if let Some(update) = search.poll() {
                let update = update.unwrap();
                matches.extend(update.matches);
                if update.finished {
                    assert!(update.denied == 0 && update.keys == 2);
                    return matches;
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    assert_eq!(find("needle", Scope::All).len(), 3);
    let by_key = Match {
        key: key.clone(),
        value: None,
    };
    assert_eq!(find("needle", Scope::Keys), [by_key]);
    let names = find("needle", Scope::Names);
    assert_eq!(names[0].value, Some(("needle name".into(), "x".into())));
    assert_eq!(find("the needle", Scope::Data).len(), 1);
    assert_eq!(find("42", Scope::Data)[0].key, fixture.key);
}

#[test]
fn exports_files_that_windows_reads_back() {
    let fixture = Fixture::new("export");
    let key = fixture.add_key(&fixture.key, "exported");
    // Windows may complete text without a terminator when it imports it.
    let complete = |value: &Value| !["odd text", "no end"].contains(&value.name.as_str());
    for value in samples().into_iter().filter(complete) {
        fixture.set(&key, value);
    }
    let before = Tree::read(&key).unwrap();
    let file = fixture.folder.join("export.reg");
    assert_eq!(export(&key, &file), Ok(0));
    fixture.apply(Change::DeleteKey(key.clone()));
    import(&file).unwrap();
    assert_eq!(Tree::read(&key).unwrap(), before);

    let line = |value: &Value| reg_line(value).unwrap();
    assert_eq!(line(&text("a", r#"b\"c""#)), "\"a\"=\"b\\\\\\\"c\\\"\"\r\n");
    let number = value("", REG_DWORD, &[0x2a, 0, 0, 0]);
    assert_eq!(line(&number), "@=dword:0000002a\r\n");

    let broken = fixture.folder.join("broken.reg");
    fs::write(&broken, "not a registry file").unwrap();
    assert!(import(&broken).is_err());
    assert!(export(&key.child("missing"), &file).is_err());
}

#[test]
fn window_request_accepts_only_a_registry_key() {
    let key = Location::parse(r"HKLM\SOFTWARE\a b & c").unwrap();
    let arguments = [WINDOW_ARGUMENT.to_owned(), to_hex(&key.to_string())];
    assert_eq!(parse_request(&arguments), Some(key));
    for invalid in [
        vec![WINDOW_ARGUMENT.to_owned()],
        vec![WINDOW_ARGUMENT.to_owned(), "zz".into()],
        vec![WINDOW_ARGUMENT.to_owned(), to_hex(r"C:\Windows")],
        vec![arguments[0].clone(), arguments[1].clone(), "x".into()],
    ] {
        assert_eq!(parse_request(&invalid), None);
    }
}
