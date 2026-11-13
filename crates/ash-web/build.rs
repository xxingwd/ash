use std::{env, error::Error, fs, path::Path, process::Command};

fn main() -> Result<(), Box<dyn Error>> {
    if env::var_os("CARGO_FEATURE_EMBEDDED_UI").is_none() {
        fs::write(
            Path::new(&env::var("OUT_DIR")?).join("web_assets.rs"),
            "pub(super) const ASSETS: &[(&str, &str, &[u8])] = &[];\n",
        )?;
        return Ok(());
    }
    let root = Path::new(&env::var("CARGO_MANIFEST_DIR")?)
        .join("../..")
        .canonicalize()?;
    let output = env::var("OUT_DIR")?;
    // Cargo builds must not reinstall dependencies used by a running Vite server.
    let web = root.join("web");
    let frontend = Path::new(&output).join("frontend/web");
    fs::create_dir_all(&frontend)?;
    for source in [
        "src",
        "public",
        "index.html",
        "mermaid-frame.html",
        "package.json",
        "package-lock.json",
        "tsconfig.json",
        "vite.config.ts",
    ] {
        println!("cargo:rerun-if-changed={}", web.join(source).display());
        copy(&web.join(source), &frontend.join(source))?;
    }
    // Development/build tools are only needed at compile time. Every resulting chunk,
    // font and license is embedded, including assets loaded through dynamic imports.
    let installed = frontend.join("node_modules/.ash-dependencies");
    let expected = [
        fs::read(frontend.join("package.json"))?,
        fs::read(frontend.join("package-lock.json"))?,
    ]
    .concat();
    if fs::read(&installed).ok().as_deref() != Some(expected.as_slice()) {
        npm(&frontend, &["ci", "--no-audit", "--no-fund"], &output)?;
        fs::write(installed, expected)?;
    }
    let dist = Path::new(&output).join("web");
    npm(
        &frontend,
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

fn copy(source: &Path, destination: &Path) -> std::io::Result<()> {
    if source.is_dir() {
        if destination.exists() {
            fs::remove_dir_all(destination)?;
        }
        fs::create_dir_all(destination)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            copy(&entry.path(), &destination.join(entry.file_name()))?;
        }
    } else {
        fs::copy(source, destination)?;
    }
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
