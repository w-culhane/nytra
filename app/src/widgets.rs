//! Reusable controls styled after iced's stock widgets (as soltra uses them).

use dioxus::prelude::*;

use crate::icons::{Icon, Svg};

/// iced-style pick list: a field showing the current choice and a menu below it.
///
/// Mouse: click to open, click an option or outside to close; the wheel over the
/// closed field cycles options (as in soltra). Keyboard: Enter/Space opens and
/// picks, arrows move (or cycle when closed), Escape closes.
#[component]
pub fn Dropdown(
    options: Vec<&'static str>,
    selected: usize,
    on_select: EventHandler<usize>,
    title: String,
    #[props(default)] disabled: bool,
    #[props(default)] class: String,
) -> Element {
    let mut open = use_signal(|| false);
    let mut highlighted = use_signal(|| selected);
    let n = options.len();
    let step = move |from: usize, down: bool| {
        if down {
            (from + 1) % n
        } else {
            (from + n - 1) % n
        }
    };
    let mut pick = move |i: usize| {
        open.set(false);
        if i != selected {
            on_select.call(i);
        }
    };

    rsx! {
        div { class: "dropdown {class}", class: if open() { "open" },
            button {
                class: "dropdown-field",
                r#type: "button",
                title: "{title}",
                disabled,
                aria_haspopup: "listbox",
                aria_expanded: "{open}",
                onclick: move |_| {
                    highlighted.set(selected);
                    open.toggle();
                },
                onkeydown: move |e: KeyboardEvent| match e.key() {
                    Key::Named(NamedKey::ArrowDown) | Key::Named(NamedKey::ArrowUp) => {
                        e.prevent_default();
                        let down = e.key() == Key::Named(NamedKey::ArrowDown);
                        if open() {
                            highlighted.set(step(highlighted(), down));
                        } else {
                            pick(step(selected, down));
                        }
                    }
                    Key::Character(ref c) if open() && (c == "j" || c == "k") => {
                        e.prevent_default();
                        highlighted.set(step(highlighted(), c == "j"));
                    }
                    Key::Named(NamedKey::Home) if open() => {
                        e.prevent_default();
                        highlighted.set(0);
                    }
                    Key::Named(NamedKey::End) if open() => {
                        e.prevent_default();
                        highlighted.set(n.saturating_sub(1));
                    }
                    Key::Named(NamedKey::Enter) if open() => {
                        e.prevent_default();
                        pick(highlighted());
                    }
                    Key::Character(c) if c == " " && open() => {
                        e.prevent_default();
                        pick(highlighted());
                    }
                    Key::Named(NamedKey::Escape) if open() => {
                        e.prevent_default();
                        open.set(false);
                    }
                    _ => {}
                },
                onwheel: move |e: WheelEvent| {
                    let dy = e.delta().strip_units().y;
                    if !open() && dy != 0.0 {
                        pick(step(selected, dy > 0.0));
                    }
                },
                span { class: "dropdown-label", "{options[selected]}" }
                Svg { icon: Icon::ChevronDown }
            }
            if open() {
                // Catches clicks outside the menu to close it.
                div { class: "dropdown-backdrop", onclick: move |_| open.set(false) }
                div { class: "dropdown-menu", role: "listbox",
                    for (i, label) in options.iter().enumerate() {
                        div {
                            key: "{i}",
                            class: "option",
                            class: if i == highlighted() { "highlighted" },
                            role: "option",
                            aria_selected: "{i == selected}",
                            onmouseenter: move |_| highlighted.set(i),
                            onclick: move |_| pick(i),
                            "{label}"
                        }
                    }
                }
            }
        }
    }
}

/// Text field with soltra's clear button, which appears once there is text.
/// Escape also clears.
#[component]
pub fn SearchField(value: String, placeholder: String, on_input: EventHandler<String>) -> Element {
    let searching = !value.is_empty();
    rsx! {
        div { class: "search", class: if searching { "searching" },
            input {
                // Not type=search: WebKit would add its own clear button.
                r#type: "text",
                placeholder: "{placeholder}",
                value: "{value}",
                oninput: move |e| on_input.call(e.value()),
                onkeydown: move |e: KeyboardEvent| {
                    if e.key() == Key::Named(NamedKey::Escape) && searching {
                        e.prevent_default();
                        on_input.call(String::new());
                    }
                },
            }
            if searching {
                button {
                    class: "clear",
                    r#type: "button",
                    title: "Clear search",
                    // Mouse only; Escape covers the keyboard.
                    tabindex: "-1",
                    onclick: move |_| on_input.call(String::new()),
                    Svg { icon: Icon::Close }
                }
            }
        }
    }
}
