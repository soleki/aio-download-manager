//! Small manual probe for MEGA public links.
//!
//! Usage:
//!   cargo run -p aio-mega --example probe -- <mega-url> [download-dir]

use std::path::PathBuf;

use aio_mega::{MegaDownloadOptions, MegaDownloader};

#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    let url = args.next().expect("usage: probe <mega-url> [download-dir]");
    let download_dir = args.next().map(PathBuf::from);
    let downloader = MegaDownloader::new();

    match downloader.get_public_link_info(&url).await {
        Ok(files) => {
            for file in &files {
                println!(
                    "{}  {:>12}  {}  key={}  folder={}  {}",
                    if file.is_folder { "DIR " } else { "FILE" },
                    file.size,
                    file.handle,
                    file.key.is_some(),
                    file.folder_handle.is_some(),
                    file.path
                );
            }

            if let Some(dir) = download_dir {
                let mut selected: Vec<_> = files
                    .iter()
                    .filter(|file| !file.is_folder)
                    .cloned()
                    .collect();
                if std::env::var("PROBE_ONE").is_ok() {
                    selected.sort_by_key(|file| file.size);
                    selected.truncate(1);
                }
                let options = MegaDownloadOptions {
                    output_dir: dir,
                    selected_handles: selected.iter().map(|file| file.handle.clone()).collect(),
                    max_concurrent: 2,
                };
                match downloader.download_files(selected, options).await {
                    Ok(paths) => {
                        for path in paths {
                            println!("downloaded {}", path.display());
                        }
                    }
                    Err(error) => eprintln!("download error: {error}"),
                }
            }
        }
        Err(error) => eprintln!("list error: {error}"),
    }
}
