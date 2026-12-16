//! Standalone, reusable retro developer & game console module for `approximate`.
//!
//! Features hierarchical argument autocomplete (`Tab` + `Up`/`Down`), persistent retro FPS HUD
//! (`fps on|full|off`), customizable CRT themes (amber default), and live `render` commands.

pub mod command;
pub mod theme;
pub mod ui;

pub use command::{
    filter_items, tokenize_args, ArgCompleter, CommandContext, CommandEnv, CommandHandler,
    CommandMeta, CompletionItem, CompletionState, Console, FpsHudMode, LogLevel, LogLine,
};
pub use theme::ConsoleTheme;
pub use ui::{draw_console_ui, draw_fps_hud, draw_idle_hint, ConsoleTelemetry};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizer_handles_quotes_and_spaces() {
        let args = tokenize_args(r#"echo "hello otterbox" 123"#);
        assert_eq!(args, vec!["echo", "hello otterbox", "123"]);
    }

    #[test]
    fn argument_autocomplete_works_for_nested_subcommands() {
        let mut console = Console::new("TEST");
        let c1 = console.complete("render ");
        assert!(c1.items.iter().any(|i| i.insert_text == "palette"));
        assert!(c1.items.iter().any(|i| i.insert_text == "mode"));

        let c2 = console.complete("render palette pi");
        assert_eq!(c2.items.len(), 1);
        assert_eq!(c2.items[0].insert_text, "pico8");

        console.input_buf = "render palette pi".to_string();
        console.apply_completion(c2.replace_from, &c2.items[0]);
        assert_eq!(console.input_buf, "render palette pico8");
    }

    #[test]
    fn custom_commands_themes_and_fps_hud_work() {
        let mut console = Console::new("TEST");
        console.register("ping", "ping", "Test pong", |_args, ctx| {
            ctx.ok("PONG");
        });

        let mut exit = false;
        let mut status = "IDLE".to_string();
        let mut env = CommandEnv {
            #[cfg(feature = "render-commands")]
            render_config: None,
            draw_colliders: None,
            request_exit: &mut exit,
            status_tag: &mut status,
        };

        console.execute("ping", &mut env);
        assert!(console.logs().iter().any(|l| l.text == "PONG"));

        console.execute("fps full", &mut env);
        assert_eq!(console.fps_hud, FpsHudMode::Full);

        console.execute("theme green", &mut env);
        assert_eq!(console.theme.primary, ConsoleTheme::green().primary);

        console.execute("quit", &mut env);
        assert!(exit);
    }
}
