//! Update lists that hardware makers publish in a machine-readable form.
//!
//! ASUS receives the motherboard model and NVIDIA receives its own product number
//! for the graphics card; nothing else about the computer is sent. Other makers
//! block automated requests or have no such list, so they get a link instead.
use super::{Driver, Install, Inventory, Kind, Machine, Manual, Report, Source, Update, newer};
use serde_json::Value;
use std::{io::Read, time::Duration};

const ASUS: &str = "ASUS";
const ASUS_API: &str = "https://www.asus.com/support/api/product.asmx";
const NVIDIA: &str = "NVIDIA";
const NVIDIA_PRODUCTS: &str = "https://www.nvidia.com/Download/API/lookupValueSearch.aspx?TypeID=3";
const NVIDIA_DRIVERS: &str =
    "https://gfwsl.geforce.com/services_toolkit/services/com/nvidia/services/AjaxDriverService.php";
const BIOS_NOTE: &str =
    "Read the maker's steps first. An interrupted BIOS update can stop the computer from starting.";

pub(super) fn check(inventory: &Inventory, report: &mut Report) {
    let machine = &inventory.machine;
    if is_asus(machine) {
        match asus(inventory) {
            Ok(Some(updates)) => report.add(ASUS, Ok(updates)),
            Ok(None) => report.manual.push(Manual {
                subject: format!("ASUS {}", machine.board),
                reason: "ASUS has no automatic list for this model.",
                url: "https://www.asus.com/support/",
            }),
            Err(error) => report.add(ASUS, Err(error)),
        }
    } else if let Some(manual) = maker_page(machine) {
        report.manual.push(manual);
    }
    if cfg!(windows) {
        let display = |vendor: &str| {
            inventory.drivers.iter().find(|driver| {
                driver.class == "DISPLAY" && driver.hardware_id.to_uppercase().contains(vendor)
            })
        };
        if let Some(card) = display("VEN_10DE") {
            report.add(NVIDIA, nvidia(card, machine.windows_11));
        }
        if let Some(card) = display("VEN_1002") {
            report.manual.push(Manual {
                subject: card.device.clone(),
                reason: "AMD has no automatic list. Its own tool finds the right driver.",
                url: "https://www.amd.com/en/support/download/drivers.html",
            });
        }
        if let Some(card) = display("VEN_8086") {
            report.manual.push(Manual {
                subject: card.device.clone(),
                reason: "Intel has no automatic list. Its own tool finds the right driver.",
                url: "https://www.intel.com/content/www/us/en/support/detect.html",
            });
        }
    }
}

fn is_asus(machine: &Machine) -> bool {
    machine.board_maker.to_lowercase().contains("asustek") && !machine.board.is_empty()
}

fn maker_page(machine: &Machine) -> Option<Manual> {
    const PAGES: [(&str, &str); 10] = [
        ("micro-star", "https://www.msi.com/support/download"),
        ("gigabyte", "https://www.gigabyte.com/Support"),
        ("asrock", "https://www.asrock.com/support/index.asp"),
        ("dell", "https://www.dell.com/support/home"),
        ("alienware", "https://www.dell.com/support/home"),
        ("hewlett", "https://support.hp.com/drivers"),
        ("hp", "https://support.hp.com/drivers"),
        ("lenovo", "https://support.lenovo.com"),
        ("acer", "https://www.acer.com/support"),
        ("microsoft", "https://support.microsoft.com/surface"),
    ];
    // Self-built computers name no system maker, so the board is tried as well.
    [
        (&machine.maker, &machine.model),
        (&machine.board_maker, &machine.board),
    ]
    .into_iter()
    .find_map(|(maker, model)| {
        let name = maker.to_lowercase();
        // Virtual machines report Microsoft too, but have no firmware to update.
        if model.to_lowercase().contains("virtual") {
            return None;
        }
        let first = name.split([' ', ',', '.']).next()?;
        let (_, url) = PAGES.iter().find(|(key, _)| first == *key)?;
        Some(Manual {
            subject: format!("{maker} {model}"),
            reason: "This maker's BIOS and driver list can't be read automatically.",
            url,
        })
    })
}

/// `None` when ASUS does not know the model.
fn asus(inventory: &Inventory) -> Result<Option<Vec<Update>>, String> {
    let machine = &inventory.machine;
    let model = encode(&machine.board);
    let bios = fetch_json(&format!(
        "{ASUS_API}/GetPDBIOS?website=global&model={model}"
    ))?;
    let drivers = if cfg!(windows) {
        // 52 and 45 are the API's numbers for 64-bit Windows 11 and 10.
        let system = if machine.windows_11 { 52 } else { 45 };
        fetch_json(&format!(
            "{ASUS_API}/GetPDDrivers?website=global&model={model}&osid={system}"
        ))?
    } else {
        Value::Null
    };
    if files(&bios).next().is_none() && files(&drivers).next().is_none() {
        return Ok(None);
    }
    let page = |section: &str| {
        Source::Page(format!(
            "https://www.asus.com/supportonly/{}/{section}/",
            encode(&machine.board.to_lowercase())
        ))
    };
    let mut updates = Vec::new();
    updates.extend(asus_bios(&bios, machine, page("helpdesk_bios")));
    updates.extend(asus_drivers(
        &drivers,
        &inventory.drivers,
        &page("helpdesk_download"),
    ));
    Ok(Some(updates))
}

/// Every file in an ASUS answer with the name of its group.
fn files(answer: &Value) -> impl Iterator<Item = (&str, &Value)> {
    answer["Result"]["Obj"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|group| {
            let name = group["Name"].as_str().unwrap_or_default();
            group["Files"]
                .as_array()
                .into_iter()
                .flatten()
                .map(move |file| (name, file))
        })
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default().trim()
}

/// The newest stable version among `files`; betas are marked `IsRelease: "0"`.
fn latest<'a>(files: impl Iterator<Item = &'a Value>) -> Option<&'a Value> {
    files
        .filter(|file| text(file, "IsRelease") == "1")
        .reduce(|best, file| {
            if newer(text(file, "Version"), text(best, "Version")) {
                file
            } else {
                best
            }
        })
}

fn asus_bios(answer: &Value, machine: &Machine, source: Source) -> Option<Update> {
    let file = latest(
        files(answer)
            .filter(|(group, _)| *group == "BIOS")
            .map(|(_, file)| file),
    )?;
    let offered = text(file, "Version");
    // Laptops report the model as well, as in "GA402RJ.319".
    let installed = machine.bios.rsplit('.').next().unwrap_or_default();
    newer(offered, installed).then(|| Update {
        kind: Kind::Firmware,
        title: format!("{} BIOS", machine.board),
        installed: installed.into(),
        offered: offered.into(),
        date: text(file, "ReleaseDate").replace('/', "-"),
        origin: ASUS,
        note: BIOS_NOTE.into(),
        source,
        // Never automatic: ASUS's own steps for this board must be followed.
        install: None,
        caution: true,
    })
}

/// Matches an ASUS download to an installed driver. Downloads are named after the
/// hardware maker and carry that driver's version, except for packages with their
/// own numbering, which the major version check leaves out.
fn asus_drivers(answer: &Value, installed: &[Driver], source: &Source) -> Vec<Update> {
    const GROUPS: [(&str, &str); 5] = [
        ("LAN", "NET"),
        ("Wireless", "NET"),
        ("Bluetooth", "BLUETOOTH"),
        ("Audio", "MEDIA"),
        ("Chipset", CHIPSET_CLASS),
    ];
    let major = |version: &str| version.split('.').next().map(str::to_owned);
    GROUPS
        .iter()
        .filter_map(|(group, class)| {
            let wireless = |driver: &Driver| {
                let name = driver.device.to_lowercase();
                ["wi-fi", "wifi", "wireless", "802.11"]
                    .iter()
                    .any(|word| name.contains(word))
            };
            installed
                .iter()
                .filter(|driver| !driver.built_in && driver.class == *class)
                .filter(|driver| *class != "NET" || wireless(driver) == (*group == "Wireless"))
                .find_map(|driver| {
                    let maker = driver.provider.split([' ', ',']).next()?.to_lowercase();
                    let file = latest(
                        files(answer)
                            .filter(|(name, _)| name == group)
                            .map(|(_, file)| file)
                            .filter(|file| {
                                let version = text(file, "Version");
                                let title = text(file, "Title").to_lowercase();
                                !maker.is_empty()
                                    && title.contains(&maker)
                                    && fits_chip(&title, driver)
                                    && if *class == CHIPSET_CLASS {
                                        // The group also holds drivers for NPUs.
                                        title.contains("chipset driver")
                                    } else {
                                        major(version) == major(&driver.version)
                                    }
                            }),
                    )?;
                    let offered = text(file, "Version");
                    newer(offered, &driver.version).then(|| Update {
                        kind: Kind::Driver,
                        title: driver.device.clone(),
                        installed: driver.version.clone(),
                        offered: offered.into(),
                        date: text(file, "ReleaseDate").replace('/', "-"),
                        origin: ASUS,
                        note: format!(
                            "Download name: {}",
                            text(file, "Title").split('<').next().unwrap_or_default()
                        ),
                        source: source.clone(),
                        install: asus_install(file),
                        caution: false,
                    })
                })
        })
        .collect()
}

/// Only for files on ASUS's download server that come with a checksum.
fn asus_install(file: &Value) -> Option<Install> {
    let url = text(&file["DownloadUrl"], "Global").split('?').next()?;
    let sha256 = text(file, "sha256");
    (cfg!(windows)
        && url.starts_with("https://dlcdnets.asus.com/")
        && url.ends_with(".zip")
        && sha256.len() == 64
        && sha256.bytes().all(|byte| byte.is_ascii_hexdigit()))
    .then(|| Install::Asus {
        // Some folder names contain spaces.
        url: url.replace(' ', "%20"),
        sha256: sha256.into(),
    })
}

fn nvidia_install(info: &Value) -> Option<Install> {
    let url = text(info, "DownloadURL");
    let host = url.strip_prefix("https://")?.split('/').next()?;
    (cfg!(windows) && host.ends_with(".download.nvidia.com") && url.ends_with(".exe"))
        .then(|| Install::Nvidia { url: url.into() })
}

/// A download that names a chip, such as "RTL8125", must match the device's
/// hardware ID. A board is sold with different Wi-Fi chips over time, and their
/// drivers share one list.
fn fits_chip(title: &str, driver: &Driver) -> bool {
    title
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter_map(|word| {
            let digits = word.trim_start_matches(|c: char| c.is_ascii_alphabetic());
            let letters = word.len() - digits.len();
            ((2..=3).contains(&letters)
                && digits.len() == 4
                && digits.bytes().all(|byte| byte.is_ascii_digit()))
            .then_some(digits)
        })
        .all(|digits| driver.hardware_id.contains(digits) || driver.device.contains(digits))
}

/// Class given to the installed chipset package, which is not a device driver.
pub(super) const CHIPSET_CLASS: &str = "CHIPSET";

fn nvidia(card: &Driver, windows_11: bool) -> Result<Vec<Update>, String> {
    let products = fetch(NVIDIA_PRODUCTS)?;
    let (series, product) = nvidia_product(&products, &card.device)
        .ok_or_else(|| format!("{} is not in its product list.", card.device))?;
    // 135 and 57 are the API's numbers for Windows 11 and 64-bit Windows 10.
    let system = if windows_11 { 135 } else { 57 };
    let answer = fetch_json(&format!(
        "{NVIDIA_DRIVERS}?func=DriverManualLookup&psfid={series}&pfid={product}&osID={system}&languageCode=1033&isWHQL=1&dch=1&sort1=0&numberOfResults=1"
    ))?;
    Ok(nvidia_update(&answer, card).into_iter().collect())
}

/// Finds the series and product numbers for a card in NVIDIA's XML list.
fn nvidia_product(xml: &str, device: &str) -> Option<(u32, u32)> {
    let plain = |name: &str| {
        name.trim()
            .trim_start_matches("NVIDIA ")
            .to_lowercase()
            .replace("&amp;", "&")
    };
    let wanted = plain(device);
    let between = |text: &str, start: &str, end: &str| -> Option<String> {
        let rest = text.split_once(start)?.1;
        Some(rest.split_once(end)?.0.to_owned())
    };
    xml.split("<LookupValue ").skip(1).find_map(|entry| {
        (plain(&between(entry, "<Name>", "</Name>")?) == wanted).then_some(())?;
        Some((
            between(entry, "ParentID=\"", "\"")?.parse().ok()?,
            between(entry, "<Value>", "</Value>")?.parse().ok()?,
        ))
    })
}

/// Windows shows 610.88 as 32.0.16.1088: the last five digits.
fn nvidia_version(windows: &str) -> Option<String> {
    if windows.split('.').count() != 4 {
        return None;
    }
    let mut parts = windows.rsplit('.');
    let (last, previous) = (parts.next()?, parts.next()?);
    let digits = format!("{previous}{last:0>4}");
    if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let digits = digits.get(digits.len().checked_sub(5)?..)?;
    Some(format!("{}.{}", &digits[..3], &digits[3..]))
}

fn nvidia_update(answer: &Value, card: &Driver) -> Option<Update> {
    let info = &answer["IDS"][0]["downloadInfo"];
    let offered = text(info, "Version");
    let installed = nvidia_version(&card.version)?;
    // The page comes from the answer, so only NVIDIA's own site is accepted.
    let page = Some(text(info, "DetailsURL"))
        .filter(|url| url.starts_with("https://www.nvidia.com/"))
        .unwrap_or("https://www.nvidia.com/en-us/drivers/");
    newer(offered, &installed).then(|| Update {
        kind: Kind::Driver,
        title: card.device.clone(),
        installed,
        offered: offered.into(),
        date: chrono::NaiveDate::parse_from_str(text(info, "ReleaseDateTime"), "%a %b %d, %Y")
            .map_or_else(|_| String::new(), |date| date.to_string()),
        origin: NVIDIA,
        note: String::new(),
        source: Source::Page(page.into()),
        install: nvidia_install(info),
        caution: false,
    })
}

/// Percent-encodes one URL component.
fn encode(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(byte).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

fn fetch(url: &str) -> Result<String, String> {
    const MAX: u64 = 8 * 1024 * 1024;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .https_only(true)
        .max_redirects(5)
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(Some(Duration::from_secs(30)))
        .user_agent(concat!("VijiDeck/", env!("CARGO_PKG_VERSION")))
        .build()
        .into();
    let body = agent
        .get(url)
        .call()
        .map_err(|error| error.to_string())?
        .into_body();
    let mut bytes = Vec::new();
    body.into_reader()
        .take(MAX)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn fetch_json(url: &str) -> Result<Value, String> {
    serde_json::from_str(fetch(url)?.trim_start_matches('\u{feff}'))
        .map_err(|_| "The answer could not be read.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn driver(device: &str, class: &str, provider: &str, version: &str) -> Driver {
        Driver {
            device: device.into(),
            class: class.into(),
            provider: provider.into(),
            version: version.into(),
            ..Default::default()
        }
    }

    fn group(name: &str, files: &[(&str, &str, &str)]) -> Value {
        let files: Vec<_> = files
            .iter()
            .map(|(title, version, release)| {
                json!({"Title": title, "Version": version, "IsRelease": release, "ReleaseDate": "2026/10/27"})
            })
            .collect();
        json!({"Name": name, "Files": files})
    }

    #[test]
    fn offers_the_newest_stable_bios_only() {
        let answer = json!({"Result": {"Obj": [
            group("BIOS", &[("", "4017", "0"), ("", "3886", "1"), ("", "4005", "1")]),
            group("BIOS-Updating Tool", &[("", "9999", "1")]),
        ]}});
        let source = Source::Page("https://example.com".into());
        let bios = |installed: &str| {
            let machine = Machine {
                board: "Board".into(),
                bios: installed.into(),
                ..Default::default()
            };
            asus_bios(&answer, &machine, source.clone())
        };
        let update = bios("3886").unwrap();
        assert_eq!(
            (update.offered.as_str(), update.date.as_str()),
            ("4005", "2026-10-27")
        );
        assert_eq!(update.kind, Kind::Firmware);
        assert_eq!(bios("GA402RJ.319").unwrap().installed, "319");
        assert!(bios("4005").is_none());
        assert!(
            bios("4017").is_none(),
            "an installed beta is not downgraded"
        );
        assert!(bios("").is_none());
    }

    #[test]
    fn matches_downloads_to_the_installed_hardware() {
        let answer = json!({"Result": {"Obj": [
            group("LAN", &[("Realtek RTL8125 LAN driver", "1125.27.50.919", "1"), ("Realtek RTL8126 LAN", "1125.50.0.0", "1"), ("Intel LAN", "1125.99.0.0", "1")]),
            group("Wireless", &[("MediaTek MT7922 WiFi driver", "3.6.0.1425", "1"), ("MediaTek WiFi Driver V3.5<br/>", "3.5.0.1349", "1")]),
            group("Bluetooth", &[("MediaTek MT7922 Bluetooth", "1.1147.0.610", "1")]),
            group("Audio", &[("Realtek Audio Driver", "6.0.9686.1", "1")]),
            group("Chipset", &[("AMD Chipset Driver", "8.09.10.2141", "1"), ("AMD NPU driver", "32.0.203.242", "1")]),
            group("VGA Drivers", &[("AMD Graphics Driver", "2026.11.23", "1")]),
        ]}});
        let mut installed = [
            driver(
                "Realtek Gaming 2.5GbE Family Controller",
                "NET",
                "Realtek",
                "1125.21.903.2024",
            ),
            driver(
                "RZ608 Wi-Fi 6E 80MHz",
                "NET",
                "MediaTek, Inc.",
                "3.4.0.1063",
            ),
            driver(
                "RZ608 Bluetooth(R) Adapter",
                "BLUETOOTH",
                "Mediatek Inc.",
                "1.1038.0.440",
            ),
            driver("Virtual Mic", "MEDIA", "Someone", "1.0.2.0"),
            driver(
                "Realtek High Definition Audio",
                "MEDIA",
                "Realtek Semiconductor Corp.",
                "6.0.9686.1",
            ),
            driver("AMD Chipset Software", CHIPSET_CLASS, "AMD", "7.01.08.129"),
            driver(
                "AMD Radeon(TM) Graphics",
                "DISPLAY",
                "Advanced Micro Devices",
                "32.0.21042.62",
            ),
        ];
        installed[0].hardware_id = "PCI\\VEN_10EC&DEV_8125".into();
        installed[1].hardware_id = "PCI\\VEN_14C3&DEV_0608".into();
        let source = Source::Page("https://example.com".into());
        let updates = asus_drivers(&answer, &installed, &source);
        let offers: Vec<_> = updates
            .iter()
            .map(|update| (update.title.as_str(), update.offered.as_str()))
            .collect();
        assert_eq!(
            offers,
            [
                ("Realtek Gaming 2.5GbE Family Controller", "1125.27.50.919"),
                ("RZ608 Wi-Fi 6E 80MHz", "3.5.0.1349"),
                ("AMD Chipset Software", "8.09.10.2141"),
            ]
        );
        assert_eq!(updates[1].note, "Download name: MediaTek WiFi Driver V3.5");
    }

    #[test]
    fn reads_nvidia_products_versions_and_answers() {
        let xml = r#"<LookupValue ParentID="131"><Name>NVIDIA GeForce RTX 5070</Name><Value>1070</Value></LookupValue>
            <LookupValue ParentID="131"><Name>GeForce RTX 5070 Ti</Name><Value>1068</Value></LookupValue>"#;
        assert_eq!(
            nvidia_product(xml, "NVIDIA GeForce RTX 5070 Ti"),
            Some((131, 1068))
        );
        assert_eq!(nvidia_product(xml, "NVIDIA GeForce RTX 9999"), None);
        assert_eq!(nvidia_version("32.0.16.1088").as_deref(), Some("610.88"));
        assert_eq!(nvidia_version("31.0.15.5222").as_deref(), Some("552.22"));
        for invalid in ["", "1", "1.2", "a.b.c.d"] {
            assert_eq!(nvidia_version(invalid), None, "{invalid}");
        }
        let card = driver("Card", "DISPLAY", "NVIDIA", "32.0.16.1088");
        let answer = |version: &str, page: &str| json!({"IDS": [{"downloadInfo": {"Version": version, "ReleaseDateTime": "Tue Dec 01, 2026", "DetailsURL": page}}]});
        let update = nvidia_update(&answer("621.47", "https://evil.example/"), &card).unwrap();
        assert_eq!(
            (update.installed.as_str(), update.date.as_str()),
            ("610.88", "2026-12-01")
        );
        assert_eq!(
            update.source,
            Source::Page("https://www.nvidia.com/en-us/drivers/".into())
        );
        assert!(nvidia_update(&answer("610.88", ""), &card).is_none());
        assert!(nvidia_update(&json!({"IDS": []}), &card).is_none());
    }

    #[test]
    fn installs_only_checked_files_from_the_makers_servers() {
        let asus = |url: &str, sha256: &str| {
            asus_install(&json!({"DownloadUrl": {"Global": url}, "sha256": sha256}))
        };
        let sum = "A1".repeat(32);
        let expected = cfg!(windows).then(|| Install::Asus {
            url: "https://dlcdnets.asus.com/pub/Socket%20AM5/driver.zip".into(),
            sha256: sum.clone(),
        });
        let url = "https://dlcdnets.asus.com/pub/Socket AM5/driver.zip?model=A B";
        assert_eq!(asus(url, &sum), expected);
        assert_eq!(asus(url, ""), None);
        assert_eq!(asus("https://evil.example/driver.zip", &sum), None);
        let nvidia = |url: &str| nvidia_install(&json!({"DownloadURL": url}));
        let url = "https://us.download.nvidia.com/Windows/1/driver.exe";
        assert_eq!(nvidia(url).is_some(), cfg!(windows));
        for invalid in [
            "http://us.download.nvidia.com/driver.exe",
            "https://evil.example/us.download.nvidia.com/driver.exe",
            "https://us.download.nvidia.com.evil.example/driver.exe",
            "",
        ] {
            assert_eq!(nvidia(invalid), None, "{invalid}");
        }
    }

    #[test]
    fn links_to_makers_without_a_readable_list() {
        let machine = |maker: &str, model: &str, board_maker: &str| Machine {
            maker: maker.into(),
            model: model.into(),
            board_maker: board_maker.into(),
            ..Default::default()
        };
        let url = |machine: &Machine| maker_page(machine).map(|manual| manual.url);
        let dell = Some("https://www.dell.com/support/home");
        assert_eq!(url(&machine("Dell Inc.", "XPS", "Dell Inc.")), dell);
        let board = machine("To be filled", "", "Micro-Star International Co., Ltd.");
        assert_eq!(url(&board), Some("https://www.msi.com/support/download"));
        assert_eq!(
            url(&machine("Microsoft Corporation", "Virtual Machine", "")),
            None
        );
        assert_eq!(url(&machine("Unknown", "", "")), None);
        assert_eq!(encode("PRIME X670E/&é"), "PRIME%20X670E%2F%26%C3%A9");
    }
}
