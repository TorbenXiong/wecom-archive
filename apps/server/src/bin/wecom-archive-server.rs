#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(target_os = "linux")]
fn run() -> Result<(), String> {
    use std::path::Path;
    use wecom_archive_server::maintenance;
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    match args.as_slice() {
        [] => wecom_archive_server::serve_linux(),
        [cmd] if cmd == "serve" => wecom_archive_server::serve_linux(),
        [cmd] if cmd == "--version" => {
            println!("{}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        [cmd, destination] if cmd == "backup" => {
            let executable = std::env::current_exe().map_err(|_| "无法定位服务程序。")?;
            maintenance::create_backup(&maintenance::data_root(), &executable, Path::new(destination))?;
            println!("备份完成。");
            Ok(())
        }
        [cmd, backup] if cmd == "verify" => {
            maintenance::verify_backup(Path::new(backup))?;
            println!("备份校验通过。");
            Ok(())
        }
        [cmd, backup, destination] if cmd == "restore" => {
            maintenance::restore_backup(Path::new(backup), Path::new(destination))?;
            println!("已恢复至新目录，请核对后使用 activate 确认恢复。");
            Ok(())
        }
        [cmd] if cmd == "activate" => maintenance::activate_restored(&maintenance::data_root()),
        _ => Err("用法：wecom-archive-server [serve | backup <目录> | verify <备份> | restore <备份> <目录> | activate | --version]".into()),
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("独立服务端只支持 Linux。");
    std::process::exit(1);
}
