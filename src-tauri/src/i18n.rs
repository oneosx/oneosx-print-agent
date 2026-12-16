//! Localized text shown by the native side (tray menu, dialogs). The web UI
//! has its own catalog in `ui/src/i18n.ts`.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    ZhCn,
    En,
}

impl Lang {
    pub fn detect() -> Self {
        Self::from_locale(sys_locale::get_locale().as_deref())
    }

    fn from_locale(locale: Option<&str>) -> Self {
        match locale {
            Some(tag) if tag.to_ascii_lowercase().starts_with("zh") => Self::ZhCn,
            _ => Self::En,
        }
    }

    pub fn text(self, key: Text) -> &'static str {
        use Text::*;
        match (self, key) {
            (Self::ZhCn, AppName) => "oneosx 打印助手",
            (Self::En, AppName) => "oneosx Print Agent",
            (Self::ZhCn, ShowWindow) => "显示窗口",
            (Self::En, ShowWindow) => "Show window",
            (Self::ZhCn, Quit) => "退出",
            (Self::En, Quit) => "Quit",
            #[cfg(windows)]
            (Self::ZhCn, WebView2MissingTitle) => "缺少 WebView2 运行时",
            #[cfg(windows)]
            (Self::En, WebView2MissingTitle) => "WebView2 Runtime is missing",
            #[cfg(windows)]
            (Self::ZhCn, WebView2MissingBody) => {
                "打印助手的界面需要 Microsoft Edge WebView2 运行时，这台电脑上没有找到。\n\n\
                 请从下面的地址下载并安装“常青版引导程序”，然后重新打开打印助手：\n\
                 https://developer.microsoft.com/microsoft-edge/webview2/"
            }
            #[cfg(windows)]
            (Self::En, WebView2MissingBody) => {
                "The print agent needs the Microsoft Edge WebView2 Runtime, which was not found on this computer.\n\n\
                 Download and install the Evergreen Bootstrapper from the address below, then start the print agent again:\n\
                 https://developer.microsoft.com/microsoft-edge/webview2/"
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Text {
    AppName,
    ShowWindow,
    Quit,
    #[cfg(windows)]
    WebView2MissingTitle,
    #[cfg(windows)]
    WebView2MissingBody,
}

#[cfg(test)]
mod tests {
    use super::Lang;

    #[test]
    fn chinese_locales_map_to_chinese() {
        for tag in ["zh-CN", "zh-Hans-CN", "zh_TW", "ZH"] {
            assert_eq!(Lang::from_locale(Some(tag)), Lang::ZhCn, "{tag}");
        }
    }

    #[test]
    fn other_or_unknown_locales_fall_back_to_english() {
        for tag in [Some("en-US"), Some("ja-JP"), None] {
            assert_eq!(Lang::from_locale(tag), Lang::En, "{tag:?}");
        }
    }
}
