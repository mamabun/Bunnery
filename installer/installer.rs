use std::borrow::Cow;
use std::path::PathBuf;

use anyhow::Result;
use installrs::{Installer, OptionKind};
use winreg::enums::REG_NONE;
use winreg::types::ToRegValue;
use winreg::RegValue;

const APP_NAME: &str = "Bunnery";
const APP_EXE: &str = "bunnery.exe";
const UNINSTALLER_EXE: &str = "uninstall.exe";
const PROG_ID: &str = "Bunnery.Image";

const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Bunnery";
const CAPABILITIES_KEY: &str = r"Software\Bunnery\Capabilities";
const REGISTERED_APPS_KEY: &str = r"Software\RegisteredApplications";
const APP_PATHS_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\App Paths\bunnery.exe";

/// Image file extensions registered for "Open with Bunnery".
const IMAGE_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "jfif", "png", "gif", "bmp", "webp", "ico", "tif", "tiff", "heic", "heif", "avif",
    "psd", "xcf", "cr2", "cr3", "crw", "dng", "nef", "nrw", "arw", "srf", "sr2", "raf", "rw2",
    "orf", "pef", "srw", "raw", "rwl", "3fr", "erf", "mef", "mos", "mrw", "x3f",
];

/// Registry value with no data (REG_NONE), as used by `OpenWithProgids`.
struct RegNone;

impl ToRegValue for RegNone {
    fn to_reg_value(&self) -> RegValue<'_> {
        RegValue {
            bytes: Cow::Borrowed(&[]),
            vtype: REG_NONE,
        }
    }
}

fn default_install_dir() -> String {
    let program_files = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into());
    format!(r"{program_files}\Bunnery")
}

fn normalized_dir_key(value: &str) -> String {
    value
        .trim()
        .trim_matches('"')
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

/// Reject relative paths, parent traversal, drive roots and system folders.
fn validate_install_dir(dir: &str) -> std::result::Result<(), String> {
    let dir = dir.trim().trim_matches('"');
    if dir.is_empty() {
        return Err("Enter an install folder.".to_string());
    }
    let path = std::path::Path::new(dir);
    if !path.is_absolute() {
        return Err("The install folder must be a full path.".to_string());
    }
    let mut has_folder = false;
    for component in path.components() {
        match component {
            std::path::Component::Prefix(_) | std::path::Component::RootDir => {}
            std::path::Component::Normal(_) => has_folder = true,
            std::path::Component::CurDir | std::path::Component::ParentDir => {
                return Err("The install folder cannot contain . or .. path parts.".to_string());
            }
        }
    }
    if !has_folder {
        return Err("Choose a folder, not a drive root.".to_string());
    }
    let key = normalized_dir_key(dir);
    for name in [
        "SystemRoot",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramW6432",
        "ProgramData",
        "LOCALAPPDATA",
        "APPDATA",
        "USERPROFILE",
    ] {
        if let Ok(value) = std::env::var(name) {
            if key == normalized_dir_key(&value) {
                return Err("Choose a folder inside a system folder, not the system folder itself.".to_string());
            }
        }
    }
    if let Ok(system_root) = std::env::var("SystemRoot") {
        let root_key = normalized_dir_key(&system_root);
        if key == root_key || key.starts_with(&format!("{root_key}\\")) {
            return Err("The install folder cannot be inside the Windows folder.".to_string());
        }
    }
    if let Ok(system_drive) = std::env::var("SystemDrive") {
        let users_key = format!("{}\\users", normalized_dir_key(&system_drive));
        if key == users_key {
            return Err("Choose a folder other than the Users folder.".to_string());
        }
    }
    Ok(())
}

fn expand_env_vars(value: &str) -> String {
    let mut out = String::new();
    let mut rest = value;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find('%') {
            let name = &after[..end];
            if let Ok(val) = std::env::var(name) {
                out.push_str(&val);
            } else {
                out.push('%');
                out.push_str(name);
                out.push('%');
            }
            rest = &after[end + 1..];
        } else {
            out.push('%');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn user_shell_folder(i: &mut Installer, name: &str, fallback: &str) -> String {
    use installrs::RegistryHive::CurrentUser;
    let value: String = i
        .registry()
        .get_value(
            CurrentUser,
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders",
            name,
        )
        .unwrap_or_else(|_| fallback.to_string());
    PathBuf::from(expand_env_vars(&value))
        .to_string_lossy()
        .into_owned()
}

fn start_menu_shortcut() -> String {
    let program_data =
        std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".to_string());
    format!(r"{program_data}\Microsoft\Windows\Start Menu\Programs\Bunnery.lnk")
}

fn set_value<V: ToRegValue>(
    i: &mut Installer,
    hive: installrs::RegistryHive,
    key: &str,
    name: &str,
    value: V,
    log: &str,
) -> Result<()> {
    let op = i.registry().set_value(hive, key, name, value);
    if log.is_empty() {
        op.install()
    } else {
        op.log(log).install()
    }
}

fn delete_key(i: &mut Installer, hive: installrs::RegistryHive, key: &str) -> Result<()> {
    i.registry().delete_key(hive, key).recursive().install()
}

fn delete_value(
    i: &mut Installer,
    hive: installrs::RegistryHive,
    key: &str,
    name: &str,
) -> Result<()> {
    i.registry().delete_value(hive, key, name).install()
}

#[link(name = "shell32")]
extern "system" {
    fn SHChangeNotify(
        w_event_id: std::os::raw::c_long,
        u_flags: std::os::raw::c_uint,
        dw_item1: *const std::ffi::c_void,
        dw_item2: *const std::ffi::c_void,
    );
}

/// Tell Explorer that file associations changed.
fn notify_associations_changed() {
    const SHCNE_ASSOCCHANGED: std::os::raw::c_long = 0x0800_0000;
    const SHCNF_IDLIST: std::os::raw::c_uint = 0x0000;
    unsafe {
        SHChangeNotify(
            SHCNE_ASSOCCHANGED,
            SHCNF_IDLIST,
            std::ptr::null(),
            std::ptr::null(),
        );
    }
}

fn register_associations(i: &mut Installer, install_dir: &str) -> Result<()> {
    use installrs::RegistryHive::{ClassesRoot, LocalMachine};

    let exe_path = format!(r"{install_dir}\{APP_EXE}");
    let open_command = format!(r#""{exe_path}" "%1""#);
    let icon_ref = format!(r#""{exe_path}",0"#);

    // ProgID used for image files.
    set_value(
        i,
        ClassesRoot,
        PROG_ID,
        "",
        "Bunnery image",
        "Registering Bunnery image type...",
    )?;
    set_value(
        i,
        ClassesRoot,
        &format!(r"{PROG_ID}\DefaultIcon"),
        "",
        icon_ref.as_str(),
        "Registering Bunnery icon...",
    )?;
    set_value(
        i,
        ClassesRoot,
        &format!(r"{PROG_ID}\shell\open\command"),
        "",
        open_command.as_str(),
        "Registering Bunnery open command...",
    )?;

    // Open With entry for bunnery.exe.
    let app_key = r"Applications\bunnery.exe";
    set_value(
        i,
        ClassesRoot,
        app_key,
        "FriendlyAppName",
        APP_NAME,
        "Registering Bunnery in Open With...",
    )?;
    set_value(
        i,
        ClassesRoot,
        app_key,
        "ApplicationDescription",
        "View and manage your photos",
        "Registering Bunnery in Open With...",
    )?;
    set_value(
        i,
        ClassesRoot,
        app_key,
        "DefaultIcon",
        icon_ref.as_str(),
        "Registering Bunnery in Open With...",
    )?;
    set_value(
        i,
        ClassesRoot,
        &format!(r"{app_key}\shell\open\command"),
        "",
        open_command.as_str(),
        "Registering Bunnery in Open With...",
    )?;

    // Default Apps capabilities.
    set_value(
        i,
        LocalMachine,
        CAPABILITIES_KEY,
        "ApplicationName",
        APP_NAME,
        "Registering Bunnery in Default Apps...",
    )?;
    set_value(
        i,
        LocalMachine,
        CAPABILITIES_KEY,
        "ApplicationDescription",
        "View and manage your photos",
        "Registering Bunnery in Default Apps...",
    )?;
    set_value(
        i,
        LocalMachine,
        CAPABILITIES_KEY,
        "ApplicationIcon",
        icon_ref.as_str(),
        "Registering Bunnery in Default Apps...",
    )?;
    set_value(
        i,
        LocalMachine,
        REGISTERED_APPS_KEY,
        APP_NAME,
        CAPABILITIES_KEY,
        "Registering Bunnery in Default Apps...",
    )?;

    for (index, ext) in IMAGE_EXTENSIONS.iter().enumerate() {
        let dot_ext = format!(".{ext}");
        let log = if index == 0 {
            "Registering image file associations..."
        } else {
            ""
        };
        // Add Bunnery to the Open With menu for this extension.
        set_value(
            i,
            ClassesRoot,
            &format!(r"{dot_ext}\OpenWithProgids"),
            PROG_ID,
            RegNone,
            log,
        )?;
        set_value(
            i,
            ClassesRoot,
            &format!(r"{app_key}\SupportedTypes"),
            dot_ext.as_str(),
            RegNone,
            "",
        )?;
        set_value(
            i,
            LocalMachine,
            &format!(r"{CAPABILITIES_KEY}\FileAssociations"),
            dot_ext.as_str(),
            PROG_ID,
            "",
        )?;
    }

    notify_associations_changed();
    Ok(())
}

fn unregister_associations(i: &mut Installer) -> Result<()> {
    use installrs::RegistryHive::{ClassesRoot, LocalMachine};

    for ext in IMAGE_EXTENSIONS {
        delete_value(
            i,
            ClassesRoot,
            &format!(r".{ext}\OpenWithProgids"),
            PROG_ID,
        )?;
    }
    delete_key(i, ClassesRoot, PROG_ID)?;
    delete_key(i, ClassesRoot, r"Applications\bunnery.exe")?;
    delete_key(i, LocalMachine, r"Software\Bunnery")?;
    delete_value(i, LocalMachine, REGISTERED_APPS_KEY, APP_NAME)?;
    delete_key(i, LocalMachine, APP_PATHS_KEY)?;

    notify_associations_changed();
    Ok(())
}

fn create_shortcut(
    i: &mut Installer,
    shortcut_path: &str,
    install_dir: &str,
    description: &str,
    log: &str,
) -> Result<()> {
    i.shortcut(shortcut_path, APP_EXE)
        .working_dir(install_dir)
        .description(description)
        .icon(APP_EXE, 0)
        .log(log)
        .install()
}

pub fn install(i: &mut Installer) -> Result<()> {
    use installrs::gui::*;
    use installrs::RegistryHive::LocalMachine;

    // No components page, but a required component lets the progress bar
    // follow the individual install steps.
    i.add_component("core", "Bunnery", "Bunnery program files", 100)
        .required();

    i.add_option("yes", OptionKind::Flag, "Skip confirmation prompts");
    i.add_option(
        "install-dir",
        OptionKind::String,
        "Install folder (default: Program Files\\Bunnery)",
    );
    i.add_option(
        "desktop-shortcut",
        OptionKind::Bool,
        "Create a desktop shortcut (true/false)",
    );
    i.add_option(
        "associations",
        OptionKind::Bool,
        "Register Bunnery as a photo app for image files (true/false)",
    );

    i.process_commandline()?;

    i.set_option_if_unset("install-dir", default_install_dir());
    i.set_option_if_unset("desktop-shortcut", true);
    i.set_option_if_unset("associations", true);

    let auto_yes = i.option::<bool>("yes").unwrap_or(false);
    if i.is_headless() && !auto_yes {
        eprintln!("Running headless install of {APP_NAME}");
        eprint!("Proceed? [y/N] ");
        std::io::Write::flush(&mut std::io::stderr()).ok();
        let mut answer = String::new();
        std::io::stdin()
            .read_line(&mut answer)
            .map_err(|e| anyhow::anyhow!("failed to read stdin: {e}"))?;
        if !matches!(answer.trim(), "y" | "Y" | "yes" | "YES") {
            return Err(anyhow::anyhow!("install cancelled by user"));
        }
    }

    let mut w = InstallerGui::new("Bunnery Setup");
    w.buttons(ButtonLabels {
        back: "< Back".into(),
        next: "Next >".into(),
        install: "Install".into(),
        uninstall: "Uninstall".into(),
        finish: "Finish".into(),
        cancel: "Cancel".into(),
    });
    w.welcome(
        "Welcome to Bunnery",
        "This installer puts Bunnery on your computer.\n\n\
         Bunnery lets you view and manage your photos.\n\n\
         Click Next to choose the install folder and shortcuts.",
    );
    w.custom_page(
        "Install options",
        "Choose where Bunnery goes and which extras to add.",
        |p| {
            p.dir_picker("install-dir", "Install folder:");
            p.checkbox(
                "desktop-shortcut",
                "Create a desktop shortcut",
            );
            p.checkbox(
                "associations",
                "Add Bunnery to the Open With menu and Default Apps for image files",
            );
        },
    )
    .on_before_leave(|i| {
        let dir: String = i.option("install-dir").unwrap_or_default();
        let dir = dir.trim().trim_matches('"').to_string();
        if dir.is_empty() {
            let _ = error("Install folder missing", "Enter an install folder.");
            return Ok(false);
        }
        if let Err(message) = validate_install_dir(&dir) {
            let _ = error("Invalid install folder", &message);
            return Ok(false);
        }
        i.set_option("install-dir", dir);
        Ok(true)
    });
    w.install_page(|i| {
        let install_dir: String = i.option("install-dir").unwrap_or_default();
        let install_dir = install_dir.trim().trim_matches('"').to_string();
        if install_dir.is_empty() {
            return Err(anyhow::anyhow!("install folder is empty"));
        }
        validate_install_dir(&install_dir).map_err(anyhow::Error::msg)?;
        i.set_out_dir(&install_dir);

        let desktop_shortcut = i.option::<bool>("desktop-shortcut").unwrap_or(true);
        let associations = i.option::<bool>("associations").unwrap_or(true);

        i.file(installrs::source!("app/bunnery.exe"), APP_EXE)
            .status("Installing Bunnery...")
            .log("Copying bunnery.exe...")
            .weight(70)
            .install()?;

        i.uninstaller(UNINSTALLER_EXE)
            .status("Installing Bunnery...")
            .log("Writing uninstall.exe...")
            .weight(10)
            .install()?;

        let uninstaller_path = format!(r"{install_dir}\{UNINSTALLER_EXE}");
        let exe_path = format!(r"{install_dir}\{APP_EXE}");

        create_shortcut(
            i,
            &start_menu_shortcut(),
            &install_dir,
            APP_NAME,
            "Creating Start Menu shortcut...",
        )?;

        if desktop_shortcut {
            let desktop = user_shell_folder(i, "Desktop", r"%USERPROFILE%\Desktop");
            let desktop_shortcut = format!(r"{desktop}\Bunnery.lnk");
            create_shortcut(
                i,
                &desktop_shortcut,
                &install_dir,
                APP_NAME,
                "Creating desktop shortcut...",
            )?;
        }

        if associations {
            register_associations(i, &install_dir)?;
        }

        // Register with Programs and Features.
        let log = "Registering Bunnery in Apps & Features...";
        set_value(i, LocalMachine, UNINSTALL_KEY, "DisplayName", APP_NAME, log)?;
        set_value(
            i,
            LocalMachine,
            UNINSTALL_KEY,
            "DisplayVersion",
            env!("CARGO_PKG_VERSION"),
            log,
        )?;
        set_value(i, LocalMachine, UNINSTALL_KEY, "Publisher", APP_NAME, log)?;
        set_value(
            i,
            LocalMachine,
            UNINSTALL_KEY,
            "DisplayIcon",
            format!(r#""{exe_path}",0"#).as_str(),
            log,
        )?;
        set_value(
            i,
            LocalMachine,
            UNINSTALL_KEY,
            "InstallLocation",
            install_dir.as_str(),
            log,
        )?;
        set_value(
            i,
            LocalMachine,
            UNINSTALL_KEY,
            "UninstallString",
            format!(r#""{uninstaller_path}""#).as_str(),
            log,
        )?;
        set_value(
            i,
            LocalMachine,
            UNINSTALL_KEY,
            "QuietUninstallString",
            format!(r#""{uninstaller_path}" --headless --yes"#).as_str(),
            log,
        )?;
        let size_kb = std::fs::metadata(&exe_path)
            .map(|m| (m.len() / 1024) as u32)
            .unwrap_or(0);
        set_value(i, LocalMachine, UNINSTALL_KEY, "EstimatedSize", size_kb, log)?;
        set_value(i, LocalMachine, UNINSTALL_KEY, "NoModify", 1u32, log)?;
        set_value(i, LocalMachine, UNINSTALL_KEY, "NoRepair", 1u32, log)?;

        // App Paths lets "Run" and other apps find bunnery.exe.
        set_value(
            i,
            LocalMachine,
            APP_PATHS_KEY,
            "",
            exe_path.as_str(),
            log,
        )?;
        set_value(
            i,
            LocalMachine,
            APP_PATHS_KEY,
            "Path",
            install_dir.as_str(),
            log,
        )?;

        i.set_status("Installation complete!");
        Ok(())
    });
    w.finish_page(
        "Bunnery is installed",
        "Click Finish to close this window.\n\n\
         Bunnery is in your Start menu. To pin it, right-click Bunnery in the Start menu and \
         select Pin to Start.\n\n\
         To make Bunnery your default photo app, open Windows Settings > Apps > Default apps, \
         search for Bunnery, and confirm the image file types you want it to open.",
    );
    w.error_page(
        "Installation failed",
        "Bunnery could not be installed. The details are shown below.",
    );

    w.run(i)?;
    Ok(())
}

pub fn uninstall(i: &mut Installer) -> Result<()> {
    use installrs::gui::*;
    use installrs::RegistryHive::LocalMachine;

    i.add_option("yes", OptionKind::Flag, "Skip confirmation prompts");
    i.add_option(
        "remove-data",
        OptionKind::Bool,
        "Also remove Bunnery app data (true/false)",
    );
    i.process_commandline()?;

    i.set_option_if_unset("remove-data", false);
    let auto_yes = i.option::<bool>("yes").unwrap_or(false);

    // On Windows this relaunches from a temp folder so the install folder
    // (including uninstall.exe) can be removed completely.
    i.enable_self_delete();

    if i.is_headless() && !auto_yes {
        eprint!("Really uninstall {APP_NAME}? [y/N] ");
        std::io::Write::flush(&mut std::io::stderr()).ok();
        let mut answer = String::new();
        std::io::stdin()
            .read_line(&mut answer)
            .map_err(|e| anyhow::anyhow!("failed to read stdin: {e}"))?;
        if !matches!(answer.trim(), "y" | "Y" | "yes" | "YES") {
            return Err(anyhow::anyhow!("uninstall cancelled by user"));
        }
    }

    let mut w = InstallerGui::new("Uninstall Bunnery");
    w.buttons(ButtonLabels {
        back: "< Back".into(),
        next: "Next >".into(),
        install: "Uninstall".into(),
        uninstall: "Uninstall".into(),
        finish: "Finish".into(),
        cancel: "Cancel".into(),
    });
    w.welcome(
        "Remove Bunnery",
        "This removes Bunnery, its shortcuts, and its file associations.\n\n\
         Click Next to continue.",
    );
    w.custom_page(
        "Uninstall options",
        "Your photos and Bunnery app data are kept by default.",
        |p| {
            p.checkbox(
                "remove-data",
                "Also remove Bunnery app data (photo database, thumbnails, and settings)",
            );
        },
    );
    w.uninstall_page(|i| {
        let remove_data = i.option::<bool>("remove-data").unwrap_or(false);

        let install_dir: String = i
            .registry()
            .get_value::<String>(LocalMachine, UNINSTALL_KEY, "InstallLocation")
            .unwrap_or_default();
        let install_dir = install_dir.trim().trim_matches('"').to_string();

        // Shortcuts.
        i.remove(start_menu_shortcut()).install()?;
        let common_desktop = std::env::var("PUBLIC")
            .map(|p| format!(r"{p}\Desktop\Bunnery.lnk"))
            .unwrap_or_default();
        if !common_desktop.is_empty() {
            i.remove(&common_desktop).install()?;
        }
        let desktop = user_shell_folder(i, "Desktop", r"%USERPROFILE%\Desktop");
        i.remove(format!(r"{desktop}\Bunnery.lnk")).install()?;
        if let Ok(app_data) = std::env::var("APPDATA") {
            i.remove(format!(
                r"{app_data}\Microsoft\Windows\Start Menu\Programs\Bunnery.lnk"
            ))
            .install()?;
        }

        unregister_associations(i)?;
        delete_key(i, LocalMachine, UNINSTALL_KEY)?;

        if remove_data {
            if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
                i.remove(format!(r"{local_app_data}\Bunnery"))
                    .status("Removing Bunnery app data...")
                    .log("Removing app data...")
                    .install()?;
            }
        }

        if !install_dir.is_empty() {
            if let Err(message) = validate_install_dir(&install_dir) {
                eprintln!("Skipping program files removal: {message}");
            } else {
                for file in [APP_EXE, UNINSTALLER_EXE] {
                    let path = format!(r"{install_dir}\{file}");
                    if std::path::Path::new(&path).exists() {
                        i.remove(&path)
                            .status("Removing Bunnery...")
                            .log("Removing program files...")
                            .install()?;
                    }
                }
                // Remove the folder only when it is empty now.
                let _ = std::fs::remove_dir(&install_dir);
            }
        }

        i.set_status("Bunnery was uninstalled.");
        Ok(())
    });
    w.finish_page(
        "Bunnery is uninstalled",
        "Click Finish to close this window.",
    );
    w.error_page(
        "Uninstall failed",
        "Bunnery could not be uninstalled. The details are shown below.",
    );

    w.run(i)?;
    Ok(())
}
