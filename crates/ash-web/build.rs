use std::{env, error::Error, fs, path::Path, process::Command};

fn main() -> Result<(), Box<dyn Error>> {
    if env::var_os("CARGO_FEATURE_EMBEDDED_UI").is_none() {
        fs::write(
            Path::new(&env::var("OUT_DIR")?).join("web_assets.rs"),
            "pub(super) const ASSETS: &[(&str, &str, &[u8])] = &[];\n",
        )?;
        return Ok(());
    }
    let web = Path::new(&env::var("CARGO_MANIFEST_DIR")?)
        .join("../../web")
        .canonicalize()?;
    for source in [
        "src",
        "public",
        "index.html",
        "package.json",
        "package-lock.json",
        "tsconfig.json",
        "vite.config.ts",
    ] {
        println!("cargo:rerun-if-changed={}", web.join(source).display());
    }
    let output = env::var("OUT_DIR")?;
    // Development/build tools are only needed at compile time. Every resulting chunk,
    // font and license is embedded, including assets loaded through dynamic imports.
    if !web.join("node_modules").is_dir() {
        npm(&web, &["ci", "--no-audit", "--no-fund"], &output)?;
    }
    let dist = Path::new(&output).join("web");
    npm(
        &web,
        &[
            "run",
            "build",
            "--",
            "--outDir",
            dist.to_str().ok_or("non-UTF-8 frontend output directory")?,
            "--emptyOutDir",
        ],
        &output,
    )?;
    let mut paths = Vec::new();
    collect(&dist, &mut paths)?;
    paths.sort();
    let mut source = String::from("pub(super) const ASSETS: &[(&str, &str, &[u8])] = &[\n");
    for path in paths {
        let name = path
            .strip_prefix(&dist)?
            .to_string_lossy()
            .replace('\\', "/");
        let mime = match path.extension().and_then(|extension| extension.to_str()) {
            Some("html") => "text/html; charset=utf-8",
            Some("js") => "text/javascript",
            Some("css") => "text/css",
            Some("woff2") => "font/woff2",
            Some("svg") => "image/svg+xml",
            Some("json") => "application/json",
            _ => "text/plain; charset=utf-8",
        };
        source.push_str(&format!(
            "    ({:?}, {:?}, include_bytes!({:?})),\n",
            format!("/{name}"),
            mime,
            path
        ));
    }
    source.push_str("];\n");
    fs::write(Path::new(&output).join("web_assets.rs"), source)?;
    Ok(())
}

fn npm(web: &Path, arguments: &[&str], output: &str) -> Result<(), Box<dyn Error>> {
    let result = Command::new(if cfg!(windows) { "npm.cmd" } else { "npm" })
        .args(arguments)
        .current_dir(web)
        .env("npm_config_cache", Path::new(output).join("npm-cache"))
        .output()?;
    if !result.status.success() {
        return Err(format!(
            "frontend build failed: {}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        )
        .into());
    }
    Ok(())
}

fn collect(directory: &Path, paths: &mut Vec<std::path::PathBuf>) -> std::io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        if path.is_dir() {
            collect(&path, paths)?;
        } else {
            paths.push(path);
        }
    }
    Ok(())
}
