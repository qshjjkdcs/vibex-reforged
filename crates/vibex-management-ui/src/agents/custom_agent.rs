//! Custom ACP Agent creation form rendered inside a centered reading-width
//! workbench stage.

use std::sync::Arc;

use nsh_core::prelude::*;
use vibex_nsh_ui::{
    NshLocale, NshTheme, accent_cta_btn, multiline_field, secondary_btn, section_card, text_field,
};

use crate::{
    agents::AgentsLocalState,
    bridge::{CustomAgentSubmit, ManagementBridge, ManagementCommand},
};

/// Render the Custom ACP Agent creation form card.
pub fn render_custom_agent_editor(
    local: AgentsLocalState,
    busy: bool,
    locale: NshLocale,
    theme: NshTheme,
    bridge: Arc<ManagementBridge>,
) -> AnyElement {
    let b_cancel = bridge.clone();
    let b_submit = bridge;

    let id_sig = local.custom_id;
    let label_sig = local.custom_label;
    let desc_sig = local.custom_description;
    let cmd_sig = local.custom_command;
    let args_sig = local.custom_args;
    let env_sig = local.custom_env;

    let id_field = form_field_block(
        locale.tr("Agent ID", "Agent ID", "Agent ID"),
        Some(locale.tr(
            "Lowercase kebab-case identifier used in settings and messages",
            "用于设置和消息的小写短横线标识",
            "用於設定與訊息的小寫連字號識別碼",
        )),
        text_field(
            id_sig,
            "my-acp-agent",
            true,
            false,
            true,
            None,
            theme,
            move |v| id_sig.set(v),
        ),
        theme,
    );

    let label_field = form_field_block(
        locale.tr("Display name", "显示名称", "顯示名稱"),
        Some(locale.tr(
            "Shown in chat and Agent lists",
            "显示在聊天和 Agent 列表中",
            "顯示在聊天與 Agent 清單中",
        )),
        text_field(
            label_sig,
            locale.tr("My ACP Agent", "我的 ACP Agent", "我的 ACP Agent"),
            false,
            false,
            true,
            None,
            theme,
            move |v| label_sig.set(v),
        ),
        theme,
    );

    let desc_field = form_field_block(
        locale.tr("Description", "描述", "描述"),
        Some(locale.tr("Optional", "可选", "選填")),
        text_field(
            desc_sig,
            locale.tr(
                "Short summary shown in Agent lists",
                "显示在 Agent 列表中的简短说明",
                "顯示在 Agent 清單中的簡短說明",
            ),
            false,
            false,
            true,
            None,
            theme,
            move |v| desc_sig.set(v),
        ),
        theme,
    );

    let cmd_field = form_field_block(
        locale.tr("ACP command", "ACP 命令", "ACP 指令"),
        Some(locale.tr(
            "Program to start: a command on PATH or a full path to an executable",
            "要启动的程序：PATH 中的命令名或可执行文件的完整路径",
            "要啟動的程式：PATH 中的指令名稱或可執行檔的完整路徑",
        )),
        text_field(cmd_sig, "npx", true, false, true, None, theme, move |v| {
            cmd_sig.set(v)
        }),
        theme,
    );

    let args_field = form_field_block(
        locale.tr("Arguments", "命令参数", "指令參數"),
        Some(locale.tr(
            "Extra startup options, separated by spaces (optional)",
            "以空格分隔的额外启动选项（可选）",
            "以空白分隔的額外啟動選項（選填）",
        )),
        text_field(
            args_sig,
            "-y @org/my-acp-agent",
            true,
            false,
            true,
            None,
            theme,
            move |v| args_sig.set(v),
        ),
        theme,
    );

    let env_field = form_field_block(
        locale.tr("Environment variables", "环境变量", "環境變數"),
        Some(locale.tr(
            "Extra environment values, one KEY=value per line (optional)",
            "额外环境变量，每行一个 KEY=value（可选）",
            "額外環境變數，每行一個 KEY=value（選填）",
        )),
        multiline_field(
            env_sig,
            "API_BASE_URL=https://example.com\nLOG_LEVEL=info",
            true,
            96.0,
            true,
            theme,
            move |v| env_sig.set(v),
        ),
        theme,
    );

    let footer = view()
        .w_full()
        .pt(px(12.0))
        .border_t_1()
        .border_color(theme.divider_border)
        .flex_row()
        .items_center()
        .justify_end()
        .gap(px(8.0))
        .child(secondary_btn(
            locale.tr("Cancel", "取消", "取消"),
            None,
            busy,
            true,
            32.0,
            theme,
            move || {
                b_cancel.send(ManagementCommand::CloseCustomAgentEditor);
            },
        ))
        .child(accent_cta_btn(
            locale.tr("Add Agent", "添加 Agent", "新增 Agent"),
            None,
            busy,
            32.0,
            theme,
            move || {
                b_submit.send(ManagementCommand::CreateCustomAgent(CustomAgentSubmit {
                    id: id_sig.get_untracked(),
                    label: label_sig.get_untracked(),
                    description: desc_sig.get_untracked(),
                    command: cmd_sig.get_untracked(),
                    args: args_sig.get_untracked(),
                    env_text: env_sig.get_untracked(),
                }));
            },
        ))
        .into_element();

    let identity_heading = form_section_heading(
        locale.tr(
            "1 · Identify the Agent",
            "1 · 识别这个 Agent",
            "1 · 識別這個 Agent",
        ),
        locale.tr(
            "Shown in chat and Agent lists. Saved with this profile.",
            "显示在聊天和 Agent 列表中，并随此配置保存。",
            "顯示在聊天與 Agent 清單中，並隨此設定儲存。",
        ),
        theme,
    );
    let launch_heading = form_section_heading(
        locale.tr(
            "2 · How Vibex launches it",
            "2 · Vibex 如何启动它",
            "2 · Vibex 如何啟動它",
        ),
        locale.tr(
            "Vibex starts this command for a chat and talks to it over ACP on standard input and output.",
            "Vibex 会在聊天时启动此命令，并通过标准输入输出以 ACP 协议与它通信。",
            "Vibex 會在聊天時啟動此指令，並透過標準輸入輸出以 ACP 協定與它通訊。",
        ),
        theme,
    );
    let divider = view()
        .w_full()
        .h(px(1.0))
        .bg(theme.divider_border)
        .into_element();

    let card = section_card(
        Some(locale.tr("Add custom ACP Agent", "添加自定义 ACP Agent", "新增自訂 ACP Agent")),
        Some(locale.tr(
            "Register a local Agent Client Protocol (ACP) executable so Vibex can launch and manage sessions with it.",
            "注册一个本地 ACP 协议可执行程序，供 Vibex 启动并管理会话。",
            "註冊一個本機 ACP 協定可執行程式，供 Vibex 啟動並管理工作階段。",
        )),
        None,
        vec![
            view()
                .w_full()
                .p(px(12.0))
                .flex_col()
                .gap(px(14.0))
                .child(identity_heading)
                .child(id_field)
                .child(label_field)
                .child(desc_field)
                .child(divider)
                .child(launch_heading)
                .child(cmd_field)
                .child(args_field)
                .child(env_field)
                .child(footer)
                .into_element(),
        ],
        theme,
    );

    card.into_element()
}

fn form_field_block(label: &str, hint: Option<&str>, control: AnyElement, theme: NshTheme) -> View {
    let mut header = view()
        .w_full()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            text(label.to_string())
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.fg),
        );
    if let Some(hint_text) = hint {
        header = header.child(
            text(hint_text.to_string())
                .text_size(px(11.0))
                .text_color(theme.fg_muted),
        );
    }

    view()
        .w_full()
        .flex_col()
        .gap(px(6.0))
        .child(header)
        .child(control)
}

fn form_section_heading(title: &str, hint: &str, theme: NshTheme) -> AnyElement {
    view()
        .w_full()
        .flex_col()
        .gap(px(2.0))
        .child(
            text(title.to_string())
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.fg),
        )
        .child(
            text(hint.to_string())
                .text_size(px(11.5))
                .text_color(theme.fg_muted),
        )
        .into_element()
}
