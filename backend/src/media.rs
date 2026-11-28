use anyhow::{Context, Result, ensure};
use std::{env, process::Stdio, time::Duration};
use tokio::{io::AsyncWriteExt, process::Command, time::timeout};

pub async fn recognize(photo: &[u8]) -> Result<String> {
    let binary = env::var("BOT_OCR_BIN").unwrap_or_else(|_| "tesseract".into());
    let language = env::var("BOT_OCR_LANG").unwrap_or_else(|_| "chi_sim+eng+rus".into());
    let mut child = Command::new(binary)
        .args(["stdin", "stdout", "-l", &language, "--psm", "6"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut input = child.stdin.take().context("Missing OCR stdin")?;
    timeout(Duration::from_secs(20), async {
        let (written, output) = tokio::join!(
            async {
                let result = input.write_all(photo).await;
                drop(input);
                result
            },
            child.wait_with_output()
        );
        written?;
        let output = output?;
        ensure!(output.status.success(), "OCR failed");
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    })
    .await?
}

pub async fn transcribe(audio: &[u8]) -> Result<String> {
    let language = env::var("BOT_STT_LANGUAGE")
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    ensure!(
        matches!(language.as_str(), "" | "ru" | "en"),
        "Invalid BOT_STT_LANGUAGE"
    );
    let model =
        env::var("BOT_STT_MODEL").context("BOT_STT_MODEL must point to a Whisper model file")?;
    let binary = env::var("BOT_STT_BIN").unwrap_or_else(|_| "whisper-cli".into());
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("voice.ogg");
    let wav = dir.path().join("voice.wav");
    let output = dir.path().join("transcript");
    tokio::fs::write(&source, audio).await?;
    let mut ffmpeg = Command::new("ffmpeg");
    ffmpeg
        .args(["-nostdin", "-loglevel", "error", "-i"])
        .arg(&source)
        .args(["-ar", "16000", "-ac", "1", "-c:a", "pcm_s16le"])
        .arg(&wav)
        .kill_on_drop(true);
    ensure!(
        timeout(Duration::from_secs(30), ffmpeg.status())
            .await??
            .success(),
        "Audio conversion failed"
    );

    let mut whisper = Command::new(binary);
    whisper
        .args([
            "-m",
            &model,
            "-l",
            if language.is_empty() {
                "auto"
            } else {
                &language
            },
            "-otxt",
            "-of",
        ])
        .arg(&output)
        .arg("-f")
        .arg(&wav)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if env::var("BOT_STT_DEVICE").as_deref() != Ok("cuda") {
        whisper.arg("-ng");
    }
    if let Some(vad) = env::var_os("BOT_STT_VAD_MODEL").filter(|path| !path.is_empty()) {
        whisper.args(["--vad", "--vad-model"]).arg(vad);
    }
    ensure!(
        timeout(Duration::from_secs(600), whisper.status())
            .await??
            .success(),
        "Speech recognition failed"
    );
    Ok(tokio::fs::read_to_string(output.with_extension("txt"))
        .await?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" "))
}
