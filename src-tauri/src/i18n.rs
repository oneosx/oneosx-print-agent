//! Localized text shown by the native side (tray menu, dialogs, window
//! title). The web UI has its own catalogs in `ui/src/i18n/locales`; both
//! follow the `language` setting (`UiLanguage`), else the system.

use oneosx_print_agent::model::UiLanguage;

/// Same languages as `LANGUAGES` in `ui/src/i18n/index.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    ZhCn,
    ZhTw,
    En,
    Ja,
    Ko,
    Es,
    Fr,
    De,
    PtBr,
    Ru,
    Vi,
    Id,
}

impl From<UiLanguage> for Lang {
    fn from(language: UiLanguage) -> Self {
        match language {
            UiLanguage::ZhCn => Self::ZhCn,
            UiLanguage::ZhTw => Self::ZhTw,
            UiLanguage::En => Self::En,
            UiLanguage::Ja => Self::Ja,
            UiLanguage::Ko => Self::Ko,
            UiLanguage::Es => Self::Es,
            UiLanguage::Fr => Self::Fr,
            UiLanguage::De => Self::De,
            UiLanguage::PtBr => Self::PtBr,
            UiLanguage::Ru => Self::Ru,
            UiLanguage::Vi => Self::Vi,
            UiLanguage::Id => Self::Id,
        }
    }
}

impl Lang {
    /// The language for `preference` (`None` follows the system).
    pub fn detect(preference: Option<UiLanguage>) -> Self {
        let locales: Vec<String> = match preference {
            Some(_) => Vec::new(),
            None => sys_locale::get_locales().collect(),
        };
        Self::resolve(preference, locales.iter().map(String::as_str))
    }

    /// `preference` wins; else the first supported entry of `locales` (the
    /// system's preferred languages, best first); else English. Matches
    /// `resolveLanguage` in `ui/src/i18n/index.ts`.
    pub fn resolve<'a>(
        preference: Option<UiLanguage>,
        locales: impl IntoIterator<Item = &'a str>,
    ) -> Self {
        match preference {
            Some(language) => language.into(),
            None => locales
                .into_iter()
                .find_map(Self::from_locale)
                .unwrap_or(Self::En),
        }
    }

    /// Maps a BCP 47 or POSIX-style tag (`zh-Hant-HK`, `zh_CN`) to a
    /// supported language.
    fn from_locale(tag: &str) -> Option<Self> {
        let tag = tag.to_ascii_lowercase();
        let mut subtags = tag.split(['-', '_']);
        let primary = subtags.next()?;
        Some(match primary {
            "zh" => {
                let rest: Vec<&str> = subtags.collect();
                // A script subtag decides; else Taiwan, Hong Kong and Macau
                // use Traditional characters.
                if rest.contains(&"hant") {
                    Self::ZhTw
                } else if rest.contains(&"hans") {
                    Self::ZhCn
                } else if rest.iter().any(|s| matches!(*s, "tw" | "hk" | "mo")) {
                    Self::ZhTw
                } else {
                    Self::ZhCn
                }
            }
            "pt" => Self::PtBr,
            "en" => Self::En,
            "ja" => Self::Ja,
            "ko" => Self::Ko,
            "es" => Self::Es,
            "fr" => Self::Fr,
            "de" => Self::De,
            "ru" => Self::Ru,
            "vi" => Self::Vi,
            "id" => Self::Id,
            _ => return None,
        })
    }

    pub fn text(self, key: Text) -> &'static str {
        let s = self.strings();
        match key {
            Text::AppName => s.app_name,
            Text::ShowWindow => s.show_window,
            Text::Quit => s.quit,
            Text::TestLabelTitle => s.test_label_title,
            #[cfg(windows)]
            Text::StartFailedTitle => s.start_failed_title,
            #[cfg(windows)]
            Text::WebView2MissingTitle => s.webview2_missing_title,
            #[cfg(windows)]
            Text::WebView2MissingBody => s.webview2_missing_body,
        }
    }

    fn strings(self) -> &'static Strings {
        match self {
            Self::ZhCn => &ZH_CN,
            Self::ZhTw => &ZH_TW,
            Self::En => &EN,
            Self::Ja => &JA,
            Self::Ko => &KO,
            Self::Es => &ES,
            Self::Fr => &FR,
            Self::De => &DE,
            Self::PtBr => &PT_BR,
            Self::Ru => &RU,
            Self::Vi => &VI,
            Self::Id => &ID,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Text {
    AppName,
    ShowWindow,
    Quit,
    TestLabelTitle,
    #[cfg(windows)]
    StartFailedTitle,
    #[cfg(windows)]
    WebView2MissingTitle,
    #[cfg(windows)]
    WebView2MissingBody,
}

struct Strings {
    app_name: &'static str,
    show_window: &'static str,
    quit: &'static str,
    test_label_title: &'static str,
    // The dialogs only exist on Windows.
    #[cfg_attr(not(windows), allow(dead_code))]
    start_failed_title: &'static str,
    #[cfg_attr(not(windows), allow(dead_code))]
    webview2_missing_title: &'static str,
    #[cfg_attr(not(windows), allow(dead_code))]
    webview2_missing_body: &'static str,
}

/// Appends the WebView2 download page to a dialog body.
macro_rules! webview2_body {
    ($text:literal) => {
        concat!(
            $text,
            "\nhttps://developer.microsoft.com/microsoft-edge/webview2/"
        )
    };
}

const ZH_CN: Strings = Strings {
    app_name: "混沌打印助手",
    show_window: "显示窗口",
    quit: "退出",
    test_label_title: "测试标签",
    start_failed_title: "混沌打印助手无法启动",
    webview2_missing_title: "缺少 WebView2 运行时",
    webview2_missing_body: webview2_body!("缺少 WebView2 运行时。安装后重新打开："),
};

const ZH_TW: Strings = Strings {
    app_name: "混沌列印助手",
    show_window: "顯示視窗",
    quit: "結束",
    test_label_title: "測試標籤",
    start_failed_title: "混沌列印助手無法啟動",
    webview2_missing_title: "缺少 WebView2 執行階段",
    webview2_missing_body: webview2_body!("缺少 WebView2 執行階段。安裝後重新開啟："),
};

const EN: Strings = Strings {
    app_name: "oneosx Print Agent",
    show_window: "Show window",
    quit: "Quit",
    test_label_title: "Test label",
    start_failed_title: "oneosx Print Agent cannot start",
    webview2_missing_title: "WebView2 Runtime is missing",
    webview2_missing_body: webview2_body!(
        "WebView2 Runtime is missing. Install it, then start again:"
    ),
};

const JA: Strings = Strings {
    app_name: "oneosx プリントエージェント",
    show_window: "ウィンドウを表示",
    quit: "終了",
    test_label_title: "テストラベル",
    start_failed_title: "oneosx プリントエージェントを起動できません",
    webview2_missing_title: "WebView2 ランタイムがありません",
    webview2_missing_body: webview2_body!(
        "WebView2 ランタイムがありません。インストールしてから、もう一度起動してください："
    ),
};

const KO: Strings = Strings {
    app_name: "oneosx 프린트 에이전트",
    show_window: "창 보기",
    quit: "종료",
    test_label_title: "테스트 라벨",
    start_failed_title: "oneosx 프린트 에이전트를 시작할 수 없습니다",
    webview2_missing_title: "WebView2 런타임이 없습니다",
    webview2_missing_body: webview2_body!("WebView2 런타임이 없습니다. 설치한 후 다시 실행하세요:"),
};

const ES: Strings = Strings {
    app_name: "Asistente de impresión oneosx",
    show_window: "Mostrar ventana",
    quit: "Salir",
    test_label_title: "Etiqueta de prueba",
    start_failed_title: "No se puede iniciar el Asistente de impresión oneosx",
    webview2_missing_title: "Falta WebView2 Runtime",
    webview2_missing_body: webview2_body!("Falta WebView2 Runtime. Instálalo y vuelve a abrir:"),
};

const FR: Strings = Strings {
    app_name: "Assistant d'impression oneosx",
    show_window: "Afficher la fenêtre",
    quit: "Quitter",
    test_label_title: "Étiquette de test",
    start_failed_title: "Impossible de démarrer l'Assistant d'impression oneosx",
    webview2_missing_title: "WebView2 Runtime manquant",
    webview2_missing_body: webview2_body!(
        "WebView2 Runtime est manquant. Installez-le, puis relancez :"
    ),
};

const DE: Strings = Strings {
    app_name: "oneosx Druckassistent",
    show_window: "Fenster anzeigen",
    quit: "Beenden",
    test_label_title: "Testetikett",
    start_failed_title: "oneosx Druckassistent kann nicht starten",
    webview2_missing_title: "WebView2-Laufzeit fehlt",
    webview2_missing_body: webview2_body!(
        "Die WebView2-Laufzeit fehlt. Installieren Sie sie und starten Sie erneut:"
    ),
};

const PT_BR: Strings = Strings {
    app_name: "Assistente de impressão oneosx",
    show_window: "Mostrar janela",
    quit: "Sair",
    test_label_title: "Etiqueta de teste",
    start_failed_title: "Não foi possível iniciar o Assistente de impressão oneosx",
    webview2_missing_title: "WebView2 Runtime ausente",
    webview2_missing_body: webview2_body!(
        "O WebView2 Runtime não está instalado. Instale e abra novamente:"
    ),
};

const RU: Strings = Strings {
    app_name: "Помощник печати oneosx",
    show_window: "Показать окно",
    quit: "Выйти",
    test_label_title: "Тестовая этикетка",
    start_failed_title: "Не удаётся запустить Помощник печати oneosx",
    webview2_missing_title: "Нет среды WebView2",
    webview2_missing_body: webview2_body!(
        "Не установлена среда выполнения WebView2. Установите её и запустите снова:"
    ),
};

const VI: Strings = Strings {
    app_name: "Trợ lý in oneosx",
    show_window: "Hiện cửa sổ",
    quit: "Thoát",
    test_label_title: "Nhãn thử",
    start_failed_title: "Không thể khởi động Trợ lý in oneosx",
    webview2_missing_title: "Thiếu WebView2 Runtime",
    webview2_missing_body: webview2_body!("Thiếu WebView2 Runtime. Hãy cài đặt rồi mở lại:"),
};

const ID: Strings = Strings {
    app_name: "Asisten Cetak oneosx",
    show_window: "Tampilkan jendela",
    quit: "Keluar",
    test_label_title: "Label uji",
    start_failed_title: "Asisten Cetak oneosx tidak dapat dimulai",
    webview2_missing_title: "WebView2 Runtime tidak ada",
    webview2_missing_body: webview2_body!(
        "WebView2 Runtime tidak ditemukan. Instal, lalu buka lagi:"
    ),
};

#[cfg(test)]
mod tests {
    use oneosx_print_agent::model::UiLanguage;

    use super::Lang;

    #[test]
    fn system_locales_map_like_the_ui() {
        for (tag, lang) in [
            ("zh-TW", Lang::ZhTw),
            ("zh-Hant-HK", Lang::ZhTw),
            ("zh-HK", Lang::ZhTw),
            ("zh_MO", Lang::ZhTw),
            ("zh-Hans-HK", Lang::ZhCn),
            ("zh_CN", Lang::ZhCn),
            ("zh-Hans-CN", Lang::ZhCn),
            ("ZH", Lang::ZhCn),
            ("pt-PT", Lang::PtBr),
            ("pt", Lang::PtBr),
            ("ja-JP", Lang::Ja),
            ("fr-CA", Lang::Fr),
            ("de_DE.UTF-8", Lang::De),
            ("en-GB", Lang::En),
            ("xx", Lang::En),
        ] {
            assert_eq!(Lang::resolve(None, [tag]), lang, "{tag}");
        }
    }

    #[test]
    fn first_supported_locale_wins() {
        assert_eq!(Lang::resolve(None, ["xx", "ko-KR", "ja"]), Lang::Ko);
        assert_eq!(Lang::resolve(None, []), Lang::En);
    }

    #[test]
    fn preference_overrides_the_system() {
        assert_eq!(Lang::resolve(Some(UiLanguage::PtBr), ["zh-CN"]), Lang::PtBr);
        assert_eq!(Lang::resolve(Some(UiLanguage::Id), []), Lang::Id);
    }
}
