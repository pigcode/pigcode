//! CEF subprocess helper executable for macOS (`Helper`, `Helper (GPU)`, `Helper (Renderer)`,
//! `Helper (Plugin)`, `Helper (Alerts)`) and Linux.

#![cfg_attr(windows, windows_subsystem = "windows")]

use cef::args::Args;

#[cfg(target_os = "macos")]
mod clone_cleanup {
    use cef::rc::Rc as _;
    use cef::{App, CefString, CommandLine, ImplApp, ImplCommandLine, WrapApp, wrap_app};
    use std::path::Path;

    wrap_app! {
        pub struct CleanupApp {
            bundle: String,
        }

        impl App {
            fn on_before_command_line_processing(
                &self,
                _process_type: Option<&CefString>,
                command_line: Option<&mut CommandLine>,
            ) {
                let Some(cmd) = command_line else { return };
                let key = CefString::from("main-bundle-path");
                if cmd.has_switch(Some(&key)) == 0 {
                    let bundle = CefString::from(self.bundle.as_str());
                    cmd.append_switch_with_value(Some(&key), Some(&bundle));
                }
            }
        }
    }

    // Chromium starts this helper with only its process type and clone suffix.
    // CEF would otherwise pick the outer desktop app for framework lookup and
    // for the bundle ID used to locate the engine's temporary code-sign clone.
    pub fn app(exe: &Path) -> Option<App> {
        if !std::env::args_os().any(|arg| arg == "--type=code-sign-clone-cleanup") {
            return None;
        }
        let bundle = engine_bundle(exe)?.to_str()?;
        Some(CleanupApp::new(bundle.to_owned()))
    }

    fn engine_bundle(exe: &Path) -> Option<&Path> {
        let frameworks = exe
            .ancestors()
            .find(|dir| dir.ends_with("Contents/Frameworks"))?;
        frameworks.parent()?.parent()
    }

    #[test]
    fn cleanup_uses_the_engine_bundle_in_both_macos_packages() {
        for base in [
            "/Applications/Pigcode.app/Contents/Frameworks",
            "/tmp/桌面 实测/pigcode-cli/browser-engine",
        ] {
            let bundle = Path::new(base).join("Pigcode Browser Engine.app");
            let exe = bundle.join(
                "Contents/Frameworks/pigcode-cef-engine Helper.app/Contents/MacOS/pigcode-cef-engine Helper",
            );
            assert_eq!(engine_bundle(&exe), Some(bundle.as_path()));
        }
        assert_eq!(engine_bundle(Path::new("/tmp/standalone-helper")), None);
    }
}

fn main() {
    let args = Args::new();

    // macOS Seatbelt V2 sandbox: initialize `libcef_sandbox.dylib` BEFORE loading CEF framework.
    #[cfg(target_os = "macos")]
    let _sandbox = {
        let mut sandbox = cef::sandbox::Sandbox::new();
        sandbox.initialize(args.as_main_args());
        sandbox
    };

    #[cfg(target_os = "macos")]
    let exe = std::env::current_exe().expect("helper current_exe");
    #[cfg(target_os = "macos")]
    let _loader = {
        let loader = cef::library_loader::LibraryLoader::new(&exe, true);
        assert!(
            loader.load(),
            "failed to load Chromium Embedded Framework in helper"
        );
        loader
    };

    let _ = cef::api_hash(cef::sys::CEF_API_VERSION_LAST, 0);
    let code = {
        #[cfg(target_os = "macos")]
        let mut app = clone_cleanup::app(&exe);
        #[cfg(not(target_os = "macos"))]
        let mut app = None;
        cef::execute_process(
            Some(args.as_main_args()),
            app.as_mut(),
            std::ptr::null_mut(),
        )
    };

    #[cfg(target_os = "macos")]
    drop(_loader);
    #[cfg(target_os = "macos")]
    drop(_sandbox);

    std::process::exit(code);
}
