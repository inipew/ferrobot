use std::io::{IsTerminal, Write};

use anyhow::{Result, bail};
use grammers_client::{Client, SignInError};

use crate::config::Config;

async fn ask(label: &'static str, hidden: bool) -> Result<String> {
    let line = tokio::task::spawn_blocking(move || {
        if hidden {
            return rpassword::prompt_password(label);
        }
        print!("{label}");
        std::io::stdout().flush()?;
        let mut s = String::new();
        std::io::stdin().read_line(&mut s)?;
        Ok(s)
    })
    .await??;
    // A password may legitimately start or end with a space.
    let line = if hidden { line } else { line.trim().to_string() };
    if line.is_empty() {
        bail!("login dibatalkan");
    }
    Ok(line)
}

pub async fn interactive(client: &Client, config: &Config) -> Result<()> {
    if !std::io::stdin().is_terminal() {
        bail!("belum login. Jalankan `ferrobot login` di terminal dulu");
    }
    let phone = ask("Nomor telepon (format +62…): ", false).await?;
    let token = client.request_login_code(&phone, &config.api_hash).await?;
    println!("Kode login dikirim, biasanya ke aplikasi Telegram kamu.");

    let mut attempt = 1;
    let mut password = loop {
        let code = ask("Kode: ", false).await?;
        match client.sign_in(&token, &code).await {
            Ok(_) => return Ok(()),
            Err(SignInError::PasswordRequired(t)) => break t,
            Err(SignInError::InvalidCode) if attempt < 3 => {
                attempt += 1;
                println!("Kode salah.");
            }
            Err(SignInError::SignUpRequired) => {
                bail!("nomor ini belum terdaftar; daftar dulu lewat aplikasi Telegram resmi")
            }
            Err(e) => return Err(e.into()),
        }
    };

    for _ in 0..3 {
        if let Some(h) = password.hint() {
            println!("Petunjuk password: {h}");
        }
        let typed = ask("Password 2FA (tidak ditampilkan): ", true).await?;
        match client.check_password(password, typed).await {
            Ok(_) => return Ok(()),
            Err(SignInError::InvalidPassword(t)) => {
                println!("Password salah.");
                password = t;
            }
            Err(e) => return Err(e.into()),
        }
    }
    bail!("password salah 3 kali")
}
