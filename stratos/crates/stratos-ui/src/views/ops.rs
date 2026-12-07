use crate::theme::Palette;
use stratos_core::model::{Ecosystem, RunStatus};

pub fn run_status_style(p: Palette, status: RunStatus) -> (egui::Color32, &'static str) {
    match status {
        RunStatus::Success => (p.ok, "通过"),
        RunStatus::Failure => (p.danger, "失败"),
        RunStatus::InProgress => (p.accent, "运行中"),
        RunStatus::Queued => (p.warn, "排队中"),
        RunStatus::Cancelled => (p.dim, "已取消"),
        RunStatus::Skipped => (p.dim, "已跳过"),
        RunStatus::Unknown => (p.dim, "未知"),
    }
}

pub fn ecosystem_label(eco: Ecosystem) -> &'static str {
    match eco {
        Ecosystem::MinecraftMod => "MC Mod",
        Ecosystem::Rust => "Rust",
        Ecosystem::CppCmake => "C++ CMake",
        Ecosystem::CppMakefile => "C++ Make",
        Ecosystem::MultiJob => "多 Job 流水线",
        Ecosystem::Unknown => "仓库",
    }
}
