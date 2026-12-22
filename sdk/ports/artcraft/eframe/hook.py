"""Makes eframe start Bramble's backend: hook.py EGUI_CHECKOUT BRAMBLE_RS SDK

The five revisions of egui the ArtCraft programs use differ a little around the same places, so
this puts lines at places it checks rather than keeping five patches.
"""
import pathlib
import shutil
import sys

egui, backend, sdk = sys.argv[1:]
crate = pathlib.Path(egui) / "crates" / "eframe"


def put(name, old, new):
    path = crate / name
    text = path.read_text()
    if text.count(old) != 1:
        sys.exit(f"hook.py: {path} has {text.count(old)} times: {old!r}")
    path.write_text(text.replace(old, new))


shutil.copy(backend, crate / "src/native/bramble.rs")
if "owned_display_handle" in (crate / "src/epi.rs").read_text():
    put("src/native/bramble.rs", "        raw_display_handle: Err(none.clone()),\n    };", "        raw_display_handle: Err(none.clone()),\n        owned_display_handle: None,\n    };")
if "raw_input_with_key_tokens" not in (crate / "src/native/viewport_hooks.rs").read_text():
    put("src/native/bramble.rs", "raw_input_with_key_tokens(&ctx, &mut raw, &[])", "raw_input(&ctx, &mut raw)")
put("src/native/mod.rs", "mod app_icon;\n",
    '#[cfg(all(target_os = "linux", target_env = "musl"))]\npub(crate) mod bramble;\n\nmod app_icon;\n')
mac = "[target.'cfg(any(target_os = \"macos\"))'.dependencies]"
put("Cargo.toml", mac,
    "[target.'cfg(all(target_os = \"linux\", target_env = \"musl\"))'.dependencies]\n"
    f'bramble-egui = {{ path = "{sdk}/crates/bramble-egui" }}\n\n{mac}')
mode = """        if native_options.root_viewport_mode != RootViewportMode::Windowed {
            return Err(Error::UnsupportedConfiguration("Bramble shows the root window".to_owned()));
        }
""" if "RootViewportMode" in (crate / "src/epi.rs").read_text() else ""
start = """    let renderer = init_native(app_name, &mut native_options);

    match renderer {
        #[cfg(feature = "glow")]
        Renderer::Glow => {
            log::debug!("Using the glow renderer");
            native::run::run_glow("""
put("src/lib.rs", start, f"""    let renderer = init_native(app_name, &mut native_options);

    // Bramble's desktop has no winit backend and no GPU driver; its own backend does both jobs.
    #[cfg(all(target_os = "linux", target_env = "musl"))]
    {{
        _ = renderer;
{mode}        native::bramble::run(app_name, native_options, egui_ctx, app_creator)
    }}

    #[cfg(not(all(target_os = "linux", target_env = "musl")))]
    match renderer {{""" + start.split("match renderer {")[1])
