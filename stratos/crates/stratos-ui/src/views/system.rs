//! 设置与体检页：纯标签-值行 + 1px 细线分隔，零冗余边框。

use crate::actions::UiAction;
use crate::state::AppState;
use crate::theme::{Palette, ThemeMode};
use crate::widgets::{
    hairline_h, info_row, primary_button, secondary_button, surface_box, text_button, Icon,
};
use egui::{Align, Layout, RichText, ScrollArea, Ui};
use std::path::PathBuf;

pub fn show_system(
    ui: &mut Ui,
    state: &mut AppState,
    p: Palette,
    agent_snippet: &str,
    actions: &mut Vec<UiAction>,
) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("设置与体检").size(24.0).color(p.ink));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if secondary_button(ui, p, Some(Icon::Refresh), "重新体检", true).clicked() {
                actions.push(UiAction::RefreshHealth);
            }
        });
    });

    ui.add_space(16.0);
    hairline_h(ui, p);
    ui.add_space(16.0);

    ScrollArea::vertical()
        .id_salt("fog_settings_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            // 1. Appearance
            ui.horizontal(|ui| {
                ui.label(RichText::new("外观").size(14.5).color(p.ink));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if secondary_button(
                        ui,
                        p,
                        Some(if state.theme == ThemeMode::Dark {
                            Icon::Sun
                        } else {
                            Icon::Moon
                        }),
                        if state.theme == ThemeMode::Dark {
                            "切换到浅色"
                        } else {
                            "切换到深色"
                        },
                        true,
                    )
                    .clicked()
                    {
                        actions.push(UiAction::ToggleTheme(state.theme.toggle()));
                    }
                });
            });

            ui.add_space(16.0);
            hairline_h(ui, p);
            ui.add_space(16.0);

            // 2. Environment Health
            ui.label(RichText::new("链路状态").size(14.5).color(p.ink));
            ui.add_space(10.0);

            if let Some(h) = &state.health {
                info_row(
                    ui,
                    p,
                    "云端枢纽目录",
                    &h.hub_root
                        .as_ref()
                        .map(|d| d.display().to_string())
                        .unwrap_or_else(|| "未定位".to_owned()),
                    Some(if h.hub_valid { p.ink } else { p.warn }),
                );
                ui.add_space(6.0);
                info_row(
                    ui,
                    p,
                    "GitHub 账号",
                    &if h.gh_authenticated {
                        h.gh_account.clone().unwrap_or_else(|| "已登录".to_owned())
                    } else {
                        "未登录".to_owned()
                    },
                    Some(if h.gh_authenticated { p.ok } else { p.warn }),
                );
                ui.add_space(6.0);
                info_row(
                    ui,
                    p,
                    "Cloudflare R2",
                    match h.r2_reachable {
                        Some(true) => "连通正常（只读）",
                        Some(false) => "暂不可达",
                        None => "未配置本地凭据",
                    },
                    Some(match h.r2_reachable {
                        Some(true) => p.ok,
                        Some(false) => p.danger,
                        None => p.dim,
                    }),
                );
                ui.add_space(6.0);
                let env_txt = if h.env_file_present {
                    format!(
                        "权限 {} · {} 项键名（不回显值）",
                        h.env_file_mode_octal.as_deref().unwrap_or("?"),
                        h.env_keys_present.len()
                    )
                } else {
                    "未检测到 .env.local".to_owned()
                };
                info_row(
                    ui,
                    p,
                    "本地凭据",
                    &env_txt,
                    Some(if h.env_file_present && h.env_keys_missing.is_empty() {
                        p.ok
                    } else {
                        p.sub
                    }),
                );
            } else {
                ui.label(RichText::new("正在检查环境…").size(13.0).color(p.dim));
            }

            ui.add_space(16.0);
            hairline_h(ui, p);
            ui.add_space(16.0);

            // 3. Auto-tracked directories
            ui.horizontal(|ui| {
                ui.label(RichText::new("自动跟踪的工作区目录").size(14.5).color(p.ink));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if text_button(ui, p, "+ 添加跟踪目录", true).clicked() {
                        actions.push(UiAction::PickDirectory { scan: true });
                    }
                });
            });
            ui.add_space(6.0);
            if state.config.scan_roots.is_empty() {
                ui.label(
                    RichText::new("未配置目录。此外，AI Agent 在任何项目调用 stratos 时也会自动同步加入。")
                        .size(12.5)
                        .color(p.dim),
                );
            } else {
                for root in &state.config.scan_roots {
                    ui.label(
                        RichText::new(root.display().to_string())
                            .monospace()
                            .size(12.5)
                            .color(p.sub),
                    );
                }
            }

            ui.add_space(16.0);
            hairline_h(ui, p);
            ui.add_space(16.0);

            // 4. Hub root override
            ui.label(RichText::new("枢纽目录绑定").size(14.5).color(p.ink));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut state.hub_root_input)
                        .hint_text("/path/to/dev-build-hub")
                        .desired_width(400.0),
                );
                if primary_button(
                    ui,
                    p,
                    Some(Icon::Check),
                    "保存",
                    !state.hub_root_input.trim().is_empty(),
                )
                .clicked()
                {
                    actions.push(UiAction::SetHubRoot(PathBuf::from(
                        state.hub_root_input.trim(),
                    )));
                }
            });

            ui.add_space(18.0);
            hairline_h(ui, p);
            ui.add_space(16.0);

            // 5. Ambient Agent Contract
            ui.horizontal(|ui| {
                ui.label(RichText::new("AI Agent 零感契约").size(14.5).color(p.ink));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if text_button(ui, p, "复制片段", true).clicked() {
                        actions.push(UiAction::CopyText {
                            label: "Agent 契约".to_owned(),
                            text: agent_snippet.to_owned(),
                        });
                    }
                });
            });
            ui.add_space(8.0);
            surface_box(ui, p, |ui| {
                ui.style_mut().interaction.selectable_labels = true;
                ui.label(
                    RichText::new(agent_snippet)
                        .monospace()
                        .size(12.0)
                        .color(p.sub),
                );
            });
        });
}
