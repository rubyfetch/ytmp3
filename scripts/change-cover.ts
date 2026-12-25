import {
    existsSync,
    mkdirSync,
    readdirSync,
    renameSync,
    rmSync,
} from "fs";
import { join, parse } from "path";
import { spawnSync } from "child_process";
import chalk from "chalk";

const musicFolder = "./misc/Music/Music";
const tempFolder = "./temp";

// Only consider videos longer than 90 seconds and shorter than 15 minutes.
// This filters out many Shorts and full-length movies, but cannot identify
// every movie by category.
const minVideoDurationSeconds = 90;
const maxVideoDurationSeconds = 900;

const sectionStartSeconds = 30;
const sectionLengthSeconds = 5;
const frameTimestampSeconds = 3;
const searchResultCount = 20;

type SearchEntry = {
    id?: string;
    webpage_url?: string;
    url?: string;
    duration?: number;
    title?: string;
};

function ensureDirectory(path: string): void {
    mkdirSync(path, { recursive: true });
}

function run(command: string, args: string[]): string {
    const result = spawnSync(command, args, {
        encoding: "utf8",
        stdio: ["ignore", "pipe", "pipe"],
    });

    if (result.error) {
        throw result.error;
    }

    if (result.status !== 0) {
        throw new Error(
            `${command} failed:\n${result.stderr || result.stdout}`,
        );
    }

    return result.stdout.trim();
}

function hasCoverArt(mp3Path: string): boolean {
    const output = run("ffprobe", [
        "-v",
        "error",
        "-show_streams",
        "-of",
        "json",
        mp3Path,
    ]);

    const result = JSON.parse(output) as {
        streams?: Array<{
            codec_type?: string;
            disposition?: {
                attached_pic?: number | boolean;
            };
        }>;
    };

    return (
        result.streams?.some(
            (stream) =>
                stream.codec_type === "video" &&
                (stream.disposition?.attached_pic === 1 ||
                    stream.disposition?.attached_pic === true),
        ) ?? false
    );
}

function findVideoCandidates(title: string): SearchEntry[] {
    const output = run("yt-dlp", [
        "--flat-playlist",
        "--dump-single-json",
        `ytsearch${searchResultCount}:${title}`,
    ]);

    const result = JSON.parse(output) as {
        entries?: SearchEntry[];
    };

    return (result.entries ?? []).filter((entry) => {
        // Exclude results whose duration isn't known.
        if (typeof entry.duration !== "number") {
            return false;
        }

        if (
            entry.duration <= minVideoDurationSeconds ||
            entry.duration >= maxVideoDurationSeconds
        ) {
            return false;
        }

        const url =
            entry.webpage_url ??
            (entry.id
                ? `https://www.youtube.com/watch?v=${entry.id}`
                : entry.url);

        if (!url || /youtube\.com\/shorts\//i.test(url)) {
            return false;
        }

        return true;
    });
}

function getVideoUrl(entry: SearchEntry): string | undefined {
    if (entry.webpage_url) {
        return entry.webpage_url;
    }

    if (entry.id) {
        return `https://www.youtube.com/watch?v=${entry.id}`;
    }

    if (entry.url && /^[\w-]{11}$/.test(entry.url)) {
        return `https://www.youtube.com/watch?v=${entry.url}`;
    }

    return entry.url;
}

function isRateLimitError(error: unknown): boolean {
    const message = error instanceof Error ? error.message : String(error);

    return /rate.?limit|too many requests|current session has been rate-limited/i.test(
        message,
    );
}

function downloadFirstUsableClip(
    title: string,
    candidates: SearchEntry[],
    clipBase: string,
): string {
    const clipMp4 = `${clipBase}.mp4`;
    let lastError: unknown;

    for (const candidate of candidates) {
        const videoUrl = getVideoUrl(candidate);

        if (!videoUrl) {
            continue;
        }

        if (existsSync(clipMp4)) {
            rmSync(clipMp4);
        }

        try {
            run("yt-dlp", [
                "--force-overwrites",
                "--no-playlist",
                "--sleep-requests",
                "1",
                "--match-filter",
                `duration > ${minVideoDurationSeconds} & duration < ${maxVideoDurationSeconds}`,
                "--download-sections",
                `*${sectionStartSeconds}-${sectionStartSeconds + sectionLengthSeconds}`,
                "-f",
                "bv*[protocol!*=m3u8]",
                "--remux-video",
                "mp4",
                "-o",
                `${clipBase}.%(ext)s`,
                videoUrl,
            ]);

            if (existsSync(clipMp4)) {
                return clipMp4;
            }

            lastError = new Error(
                `yt-dlp completed but did not create ${clipMp4}`,
            );
        } catch (error) {
            lastError = error;

            if (isRateLimitError(error)) {
                throw new Error(
                    "YouTube rate-limited this session. Stop the run and try again later.",
                );
            }

            console.warn(
                chalk.gray(
                    `Skipping unavailable or filtered result: ${videoUrl}`,
                ),
            );
        }
    }

    const lastMessage =
        lastError instanceof Error
            ? lastError.message
            : String(lastError ?? "No candidate passed the duration filter.");

    throw new Error(
        `Could not download a suitable result for "${title}". Last error: ${lastMessage}`,
    );
}

function processMusicFile(mp3Path: string): void {
    const title = parse(mp3Path).name;

    if (hasCoverArt(mp3Path)) {
        console.log(chalk.gray(`Skipping (already has a cover): ${title}`));
        return;
    }

    console.log(chalk.yellow(`Processing: ${title}`));

    const candidates = findVideoCandidates(title);

    if (candidates.length === 0) {
        throw new Error(
            `No search results between ${minVideoDurationSeconds} and ${maxVideoDurationSeconds} seconds.`,
        );
    }

    const clipBase = join(tempFolder, "clip");
    const framePath = join(tempFolder, "frame.png");
    const outputPath = join(tempFolder, "updated.mp3");

    for (const path of [`${clipBase}.mp4`, framePath, outputPath]) {
        if (existsSync(path)) {
            rmSync(path);
        }
    }

    const clipMp4 = downloadFirstUsableClip(title, candidates, clipBase);

    try {
        run("ffmpeg", [
            "-y",
            "-ss",
            String(frameTimestampSeconds),
            "-i",
            clipMp4,
            "-frames:v",
            "1",
            framePath,
        ]);

        if (!existsSync(framePath)) {
            throw new Error(`FFmpeg did not create the image: ${framePath}`);
        }

        // Re-encode the source audio as MP3. Some files with an .mp3 extension
        // are actually Opus/WebM, which cannot be stream-copied into an MP3.
        run("ffmpeg", [
            "-y",
            "-i",
            mp3Path,
            "-i",
            framePath,
            "-map",
            "0:a:0",
            "-map",
            "1:v:0",
            "-map_metadata",
            "0",
            "-c:a",
            "libmp3lame",
            "-q:a",
            "2",
            "-c:v",
            "mjpeg",
            "-id3v2_version",
            "3",
            "-metadata:s:v",
            "title=Album cover",
            "-metadata:s:v",
            "comment=Cover (front)",
            outputPath,
        ]);

        if (!existsSync(outputPath)) {
            throw new Error(
                `FFmpeg did not create the updated MP3: ${outputPath}`,
            );
        }

        renameSync(outputPath, mp3Path);
        console.log(chalk.green(`Updated cover: ${title}`));
    } finally {
        for (const path of [clipMp4, framePath, outputPath]) {
            if (existsSync(path)) {
                rmSync(path);
            }
        }
    }
}

function main(): void {
    if (!existsSync(musicFolder)) {
        throw new Error(`Music folder not found: ${musicFolder}`);
    }

    ensureDirectory(tempFolder);

    const files = readdirSync(musicFolder)
        .filter((file) => file.toLowerCase().endsWith(".mp3"))
        .sort();

    for (const file of files) {
        try {
            processMusicFile(join(musicFolder, file));
        } catch (error) {
            const message =
                error instanceof Error ? error.message : String(error);

            console.error(chalk.red(`Failed: ${file}\n${message}`));

            if (isRateLimitError(error)) {
                console.error(
                    chalk.red(
                        "Stopping the batch because YouTube is rate-limiting this session.",
                    ),
                );
                break;
            }
        }
    }

    console.log(chalk.blue("Done"));
}

main();