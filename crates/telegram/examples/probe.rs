//! Small manual probe for Telegram post links.
//!
//! Usage:
//!   cargo run -p aio-telegram --example probe -- <t.me-url> [download-dir]

use std::path::PathBuf;

use aio_telegram::{TelegramDownloadOptions, TelegramDownloader};

#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    let url = args.next().expect("usage: probe <t.me-url> [download-dir]");
    let download_dir = args.next().map(PathBuf::from);

    let downloader = match TelegramDownloader::new() {
        Ok(downloader) => downloader,
        Err(error) => {
            eprintln!("tdln error: {error}");
            return;
        }
    };

    match downloader.extract_media_from_url(&url).await {
        Ok(files) => {
            for file in &files {
                println!(
                    "{:>12}  {}  {}",
                    file.file_size, file.mime_type, file.file_name
                );
            }

            if let Some(dir) = download_dir {
                let options = TelegramDownloadOptions {
                    output_dir: dir,
                    selected_files: files.iter().map(|file| file.id).collect(),
                    max_concurrent: 1,
                };
                match downloader.download_files(files, options, None).await {
                    Ok(paths) => {
                        for file in paths {
                            println!(
                                "downloaded {}",
                                file.local_path
                                    .map(|path| path.display().to_string())
                                    .unwrap_or_default()
                            );
                        }
                    }
                    Err(error) => eprintln!("download error: {error}"),
                }
            }
        }
        Err(error) => eprintln!("extract error: {error}"),
    }
}
