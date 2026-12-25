//! Persistent renderer preference and launcher worker mapping.
pub(crate) const MODE_KEY: &str = "bloom-renderer-mode";
/// Internal launcher preference, deliberately distinct from the strict
/// ETHRA_APP_RENDERER developer override.
pub(crate) const APP_PREFERENCE_ENV: &str = "ETHRA_APP_RENDERER_PREFERENCE";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum RendererMode {
    #[default]
    Wgpu,
    Hybrid,
}

impl RendererMode {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "wgpu" => Some(Self::Wgpu),
            "hybrid" => Some(Self::Hybrid),
            _ => None,
        }
    }

    pub(crate) fn from_setting(value: Option<&str>) -> Self {
        value.and_then(Self::parse).unwrap_or_default()
    }

    pub(crate) fn setting(self) -> &'static str {
        match self {
            Self::Wgpu => "wgpu",
            Self::Hybrid => "hybrid",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Wgpu => "WGPU (default)",
            Self::Hybrid => "Hybrid (low RAM)",
        }
    }

    // Overlay always uses its existing WGPU-with-software-fallback path;
    // Settings and watchdog keep their original renderer behavior.
    pub(crate) fn preference_for_worker(self, args: &[&str]) -> Option<&'static str> {
        if args.contains(&"--dock") || args.contains(&"--notch") {
            Some(match self {
                Self::Wgpu => "femtovg-wgpu",
                Self::Hybrid => "software",
            })
        } else {
            None
        }
    }
}

pub(crate) fn preferred_app_renderer(preference: Option<&str>, is_shell_worker: bool) -> &'static str {
    if is_shell_worker && preference == Some("software") {
        "software"
    } else {
        "femtovg-wgpu"
    }
}

/// Strict explicit override wins; a normal preference is allowed to use the
/// historical software fallback if selecting the GPU renderer fails.
pub(crate) fn select_app_with_preference<E: std::fmt::Display>(
    override_value: Option<&str>,
    preferred: &'static str,
    mut select: impl FnMut(&str) -> Result<(), E>,
) -> Result<String, E> {
    if let Some(renderer) = override_value {
        select(renderer)?;
        return Ok(renderer.to_owned());
    }
    match select(preferred) {
        Ok(()) => Ok(preferred.to_owned()),
        Err(error) if preferred == "femtovg-wgpu" => {
            eprintln!("Direct3D WGPU renderer unavailable ({error}); falling back to software");
            select("software")?;
            Ok("software".to_owned())
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renderer_mode_missing_and_invalid_preserve_wgpu_default() {
        for value in [None, Some(""), Some("bad"), Some("software")] {
            assert_eq!(RendererMode::from_setting(value), RendererMode::Wgpu);
        }
        for mode in [RendererMode::Wgpu, RendererMode::Hybrid] {
            assert_eq!(RendererMode::parse(mode.setting()), Some(mode));
        }
    }

    #[test]
    fn renderer_mode_worker_mapping_is_scoped() {
        for args in [["--dock"], ["--notch"]] {
            assert_eq!(RendererMode::Wgpu.preference_for_worker(&args), Some("femtovg-wgpu"));
            assert_eq!(RendererMode::Hybrid.preference_for_worker(&args), Some("software"));
        }
        for args in [&[][..], &["--settings"][..], &["--taskbar-watchdog"][..]] {
            assert_eq!(RendererMode::Hybrid.preference_for_worker(args), None);
        }
        assert_eq!(preferred_app_renderer(Some("software"), false), "femtovg-wgpu");
        assert_eq!(preferred_app_renderer(Some("software"), true), "software");
        assert_eq!(preferred_app_renderer(Some("unknown"), true), "femtovg-wgpu");
    }

    #[test]
    fn renderer_mode_developer_override_wins_and_gpu_failure_falls_back() {
        let mut calls = Vec::new();
        let result = select_app_with_preference(None, "femtovg-wgpu", |renderer| {
            calls.push(renderer.to_owned());
            if renderer == "femtovg-wgpu" { Err("unavailable") } else { Ok(()) }
        });
        assert_eq!(result, Ok("software".to_owned()));
        assert_eq!(calls, ["femtovg-wgpu", "software"]);

        calls.clear();
        let result = select_app_with_preference(Some("femtovg-wgpu"), "software", |renderer| {
            calls.push(renderer.to_owned());
            Err("developer override failed")
        });
        assert_eq!(result, Err("developer override failed"));
        assert_eq!(calls, ["femtovg-wgpu"]);

        assert_eq!(select_app_with_preference(None, "software", |_| Ok::<_, &str>(())), Ok("software".into()));
    }
}
