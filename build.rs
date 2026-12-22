//! The web app in ui/dist is embedded. A build without it still gives a working CLI.

fn main() {
    println!("cargo:rerun-if-changed=ui/dist");
    if !std::path::Path::new("ui/dist/index.html").exists() {
        println!("cargo:warning=ui/dist is missing, so this build has no web app. Run `bun install && bun run build` in ui/ first.");
        std::fs::create_dir_all("ui/dist").expect("ui/dist can be created");
    }
}
