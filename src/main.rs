use anyhow::{Context, Result, bail};
use clap::Parser;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::Duration,
};

#[derive(Debug, Parser)]
#[command(
    name = "ytmp3",
    version,
    about = "Download YouTube audio as MP3 and add cover art"
)]
struct Args {
    /// Text file containing one YouTube URL per line
    #[arg(short, long, default_value = "urls.txt")]
    input: PathBuf,

    /// Folder where MP3 files are saved
    #[arg(short, long, default_value = "./music")]
    download_path: PathBuf,

    /// Temporary working folder
    #[arg(long, default_value = "./temp")]
    temp_path: PathBuf,

    /// Use the video's thumbnail instead of a frame from the video
    #[arg(long, default_value_t = false)]
    use_thumbnail_instead: bool,

    /// Timestamp in seconds for the cover frame (ignored when using the thumbnail)
    #[arg(long, default_value_t = 30)]
    default_cover_timestamp_seconds: u64,

    /// Pause between downloads, in seconds
    #[arg(long, default_value_t = 2)]
    cooldown_seconds: u64,
}

fn main() {
    if let Err(error) = run() {
        eprintln!("Error: {error:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args = Args::parse();

    fs::create_dir_all(&args.download_path).with_context(|| {
        format!(
            "could not create download folder: {}",
            args.download_path.display()
        )
    })?;

    fs::create_dir_all(&args.temp_path).with_context(|| {
        format!(
            "could not create temporary folder: {}",
            args.temp_path.display()
        )
    })?;

    let input = fs::read_to_string(&args.input)
        .with_context(|| format!("could not read input file: {}", args.input.display()))?;

    let urls: Vec<&str> = input
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect();

    if urls.is_empty() {
        bail!("no URLs found in {}", args.input.display());
    }

    for (index, url) in urls.iter().enumerate() {
        println!("Processing: {url}");

        if let Err(error) = process_url(url, &args) {
            eprintln!("Failed: {url}\n{error:#}");
        }

        if index + 1 < urls.len() && args.cooldown_seconds > 0 {
            thread::sleep(Duration::from_secs(args.cooldown_seconds));
        }
    }

    println!("Done");
    Ok(())
}

fn process_url(url: &str, args: &Args) -> Result<()> {
    let title = run_command("yt-dlp", &["--no-playlist", "--print", "title", url])?
        .trim()
        .to_owned();

    if title.is_empty() {
        bail!("yt-dlp returned an empty title");
    }

    let filename = safe_filename(&title);
    let output_mp3 = args.download_path.join(format!("{filename}.mp3"));
    let temp_mp4 = args.temp_path.join("video.mp4");
    let temp_mp3 = args.temp_path.join("audio.mp3");
    let cover_path = args.temp_path.join("cover.jpg");

    remove_if_exists(&temp_mp4)?;
    remove_if_exists(&temp_mp3)?;
    remove_if_exists(&cover_path)?;

    let temp_mp4_arg = path_string(&temp_mp4)?;

    run_command(
        "yt-dlp",
        &[
            "--no-playlist",
            "-f",
            "bestvideo+bestaudio/best",
            "--merge-output-format",
            "mp4",
            "-o",
            &temp_mp4_arg,
            url,
        ],
    )?;

    if !temp_mp4.is_file() {
        bail!("yt-dlp did not create {}", temp_mp4.display());
    }

    let temp_mp3_arg = path_string(&temp_mp3)?;

    run_command(
        "ffmpeg",
        &["-y", "-i", &temp_mp4_arg, "-vn", "-q:a", "2", &temp_mp3_arg],
    )?;

    if !temp_mp3.is_file() {
        bail!("ffmpeg did not create {}", temp_mp3.display());
    }

    if args.use_thumbnail_instead {
        download_thumbnail(url, &args.temp_path, &cover_path)?;
    } else {
        extract_cover_frame(&temp_mp4, &cover_path, args.default_cover_timestamp_seconds)?;
    }

    if !cover_path.is_file() {
        bail!("cover image was not created: {}", cover_path.display());
    }

    embed_cover(&temp_mp3, &cover_path, &output_mp3)?;

    remove_if_exists(&temp_mp4)?;
    remove_if_exists(&temp_mp3)?;
    remove_if_exists(&cover_path)?;

    println!("Saved: {}", output_mp3.display());
    Ok(())
}

fn extract_cover_frame(video: &Path, cover: &Path, timestamp: u64) -> Result<()> {
    let video_arg = path_string(video)?;
    let cover_arg = path_string(cover)?;
    let timestamp_arg = timestamp.to_string();

    run_command(
        "ffmpeg",
        &[
            "-y",
            "-ss",
            &timestamp_arg,
            "-i",
            &video_arg,
            "-frames:v",
            "1",
            &cover_arg,
        ],
    )?;

    Ok(())
}

fn download_thumbnail(url: &str, temp_dir: &Path, cover_path: &Path) -> Result<()> {
    let thumbnail_template = temp_dir.join("thumbnail.%(ext)s");
    let template_arg = path_string(&thumbnail_template)?;

    run_command(
        "yt-dlp",
        &[
            "--no-playlist",
            "--skip-download",
            "--write-thumbnail",
            "--convert-thumbnails",
            "jpg",
            "-o",
            &template_arg,
            url,
        ],
    )?;

    let thumbnail = fs::read_dir(temp_dir)
        .with_context(|| format!("could not read temp folder: {}", temp_dir.display()))?
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("thumbnail.") && name.ends_with(".jpg"))
        })
        .context("yt-dlp did not create a JPG thumbnail")?;

    fs::copy(&thumbnail, cover_path).with_context(|| {
        format!(
            "could not copy thumbnail {} to {}",
            thumbnail.display(),
            cover_path.display()
        )
    })?;

    remove_if_exists(&thumbnail)?;
    Ok(())
}

fn embed_cover(audio: &Path, cover: &Path, output: &Path) -> Result<()> {
    let audio_arg = path_string(audio)?;
    let cover_arg = path_string(cover)?;
    let output_arg = path_string(output)?;

    run_command(
        "ffmpeg",
        &[
            "-y",
            "-i",
            &audio_arg,
            "-i",
            &cover_arg,
            "-map",
            "0:a:0",
            "-map",
            "1:v:0",
            "-c:a",
            "copy",
            "-c:v",
            "mjpeg",
            "-id3v2_version",
            "3",
            "-metadata:s:v",
            "title=Album cover",
            "-metadata:s:v",
            "comment=Cover (front)",
            &output_arg,
        ],
    )?;

    if !output.is_file() {
        bail!("ffmpeg did not create the output MP3: {}", output.display());
    }

    Ok(())
}

fn run_command(command: &str, args: &[&str]) -> Result<String> {
    let result = Command::new(command)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .with_context(|| {
            format!("{command} could not be started; check that it is installed and on PATH")
        })?;

    if !result.status.success() {
        let stderr = String::from_utf8_lossy(&result.stderr);
        let stdout = String::from_utf8_lossy(&result.stdout);

        let details = if stderr.trim().is_empty() {
            stdout.trim()
        } else {
            stderr.trim()
        };

        bail!(
            "{command} failed{}{}",
            result
                .status
                .code()
                .map(|code| format!(" with exit code {code}"))
                .unwrap_or_default(),
            if details.is_empty() {
                String::new()
            } else {
                format!(":\n{details}")
            }
        );
    }

    Ok(String::from_utf8_lossy(&result.stdout).into_owned())
}

fn remove_if_exists(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => {
            Err(error).with_context(|| format!("could not remove file: {}", path.display()))
        }
    }
}

fn path_string(path: &Path) -> Result<String> {
    path.to_str()
        .map(ToOwned::to_owned)
        .with_context(|| format!("path is not valid UTF-8: {}", path.display()))
}

fn safe_filename(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|character| {
            if character.is_control() || r#"/\:*?"<>|"#.contains(character) {
                '_'
            } else {
                character
            }
        })
        .collect();

    let cleaned = cleaned.trim().trim_matches('.');

    if cleaned.is_empty() {
        "untitled".to_owned()
    } else {
        cleaned.to_owned()
    }
}
