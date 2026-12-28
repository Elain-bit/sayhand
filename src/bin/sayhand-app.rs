#![windows_subsystem = "windows"]

#[tokio::main]
async fn main() {
    let _single = match sayhand::tray::acquire_single_instance() {
        Ok(Some(guard)) => guard,
        Ok(None) => {
            sayhand::tray::alert_info("SayHand", "SayHand 已在系统托盘后台运行。\n直接按快捷键即可开始，或右键托盘声波图标管理设置。");
            return;
        }
        Err(e) => {
            sayhand::tray::alert_error("SayHand 启动失败", &format!("{e:#}"));
            return;
        }
    };
    if let Err(e) = sayhand::main_tray().await {
        sayhand::tray::alert_error("SayHand 启动失败", &format!("{e:#}"));
    }
}
