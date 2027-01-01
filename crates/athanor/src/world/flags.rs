//! A map entity's `CEntityDef` flags by name, in groups, as CodeWalker's entity panel lists
//! them, with what each one does in the game.

use athanor_theme::Theme;
use gpui::{Context, Div, div, prelude::*, px};

use super::WorldView;
use crate::ui::form::{caption, checkbox, hint};
use crate::ui::icons::{Icon, icon};
use crate::ui::widgets::{Tooltip, switch};

/// Bit 2: the drawable's own collision is left out for this placement.
pub const NO_COLLISION: u32 = athanor_world::collision::NO_EMBEDDED_COLLISION;

pub struct Flag {
    pub bit: u32,
    pub label: &'static str,
    pub help: &'static str,
}

pub struct Group {
    pub name: &'static str,
    pub flags: &'static [Flag],
}

const fn f(bit: u32, label: &'static str, help: &'static str) -> Flag {
    Flag { bit, label, help }
}

pub const GROUPS: &[Group] = &[
    Group {
        name: "Placement",
        flags: &[
            f(5, "Static", "The entity never moves or breaks: it is placed as fixed map geometry."),
            f(
                0,
                "Full rotation",
                "Keep the whole rotation. Without it the game uses the heading only, so pitch and roll are lost.",
            ),
            f(1, "Low streaming priority", "Streams in after the entities around it."),
            f(18, "No ped spawns", "Peds do not spawn on or around it."),
        ],
    },
    Group {
        name: "Water",
        flags: &[
            f(16, "Underwater", "The entity sits under the water surface."),
            f(17, "Does not touch water", "The water does not test against it."),
        ],
    },
    Group {
        name: "Lights",
        flags: &[
            f(19, "Lights cast static shadows", "Its lights cast baked shadows."),
            f(20, "Lights cast dynamic shadows", "Its lights cast shadows of moving things."),
            f(
                21,
                "Lights ignore time of day",
                "Its lights stay on whatever the hour, ignoring their time settings.",
            ),
        ],
    },
    Group {
        name: "Shadows and reflections",
        flags: &[
            f(22, "Not drawn in shadows", "Casts no shadow."),
            f(23, "Only drawn in shadows", "Invisible, but still casts its shadow."),
            f(24, "Not drawn in reflections", "Left out of reflection maps."),
            f(25, "Only drawn in reflections", "Seen only in reflection maps."),
            f(26, "Not drawn in water reflections", "Left out of water reflections."),
            f(27, "Only drawn in water reflections", "Seen only in water reflections."),
            f(28, "Not drawn in mirrors", "Left out of mirror reflections."),
            f(29, "Only drawn in mirrors", "Seen only in mirrors."),
        ],
    },
    Group {
        name: "LOD",
        flags: &[
            f(3, "LOD in parent map", "Its LOD parent is in the parent map file."),
            f(4, "LOD adopt me", "A LOD in another map file may adopt it as a child."),
            f(6, "Interior LOD", "The low detail stand-in for an interior."),
            f(15, "Alternate LOD fade", "Fades between LODs with the alternate fade."),
        ],
    },
];

/// Bits with no name above, set in `flags`.
pub fn unknown_bits(flags: u32) -> u32 {
    let named = GROUPS.iter().flat_map(|g| g.flags).fold(NO_COLLISION, |m, f| m | 1 << f.bit);
    flags & !named
}

impl WorldView {
    /// Flips `mask` in the selected entity's flags, as one undoable edit.
    fn toggle_flags(&mut self, mask: u32, cx: &mut Context<Self>) {
        let Some(sel) = self.viewport.read(cx).selection() else { return };
        let mut f = sel.fields;
        f.flags ^= mask;
        self.viewport.update(cx, |v, cx| v.edit_selected(f, cx));
        self.refresh_fields(cx);
    }

    /// The selected entity's collision switch and its flags as named check boxes, in groups
    /// that fold. The switch is flag 4, "Disable embedded collisions"; whether the entity is
    /// solid is read from its model and the map's collision around it, not from the flag alone.
    pub(super) fn entity_flags(
        &self,
        flags: u32,
        verdict: &athanor_world::collision::CollisionVerdict,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let on = flags & NO_COLLISION == 0;
        let state = match verdict.solid {
            Some(true) => "Solid",
            Some(false) => "Not solid",
            None => "Unknown",
        };
        let reason = format!("{state}: {}.", verdict.reason);
        let switchable = verdict.switchable;
        let collision = div()
            .id("ent-collision")
            .mt(px(6.))
            .px(px(8.))
            .py(px(6.))
            .rounded(t.radius_small)
            .border_1()
            .border_color(t.border)
            .bg(t.input)
            .flex()
            .items_center()
            .gap(px(10.))
            .cursor_pointer()
            .hover(|s| s.border_color(t.accent))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(div().text_size(t.ui_size).text_color(t.text).child("Embedded collision"))
                    .child(div().text_size(t.small_size).text_color(t.text_faint).child(reason)),
            )
            .child(switch("ent-collision-switch", on, t).when(!switchable, |s| s.opacity(0.5)))
            .tooltip(move |_, cx| {
                Tooltip::view(
                    if switchable {
                        "Turns this entity's embedded collision (the bound inside its model file) on or off: entity flag 4, \"Disable embedded collisions\". It is saved with the map file. The map's own collision is separate .ybn files the flag does not reach; to see or edit those, set Mode to Collision at the top of this panel."
                    } else {
                        "Entity flag 4, \"Disable embedded collisions\". It changes nothing for this entity: its model has no collision the flag reaches (no bound in the model file, an empty physics dictionary, a LOD placement or an interior). The map's own collision is separate .ybn files; to see or edit those, set Mode to Collision at the top of this panel."
                    },
                    cx,
                )
            })
            .on_click(cx.listener(|this, _, _, cx| this.toggle_flags(NO_COLLISION, cx)));
        // Everything the check looked at, a row each: an entity can be solid from its model,
        // from the map's .ybn files, or both, and the flag reaches the first alone.
        let mut checks = div().mt(px(4.)).px(px(8.)).flex().flex_col().gap(px(2.));
        for (what, found) in &verdict.checks {
            checks = checks.child(
                div()
                    .flex()
                    .gap(px(8.))
                    .text_size(t.small_size)
                    .child(div().w(t.s(104.)).flex_none().text_color(t.text_faint).child(*what))
                    .child(div().flex_1().min_w_0().text_color(t.text_muted).child(found.clone())),
            );
        }

        let mut col = div()
            .flex()
            .flex_col()
            .child(caption("Flags", t))
            .child(collision)
            .child(caption("Collision check", t))
            .child(checks);
        for (gi, g) in GROUPS.iter().enumerate() {
            let open = self.flag_groups & 1 << gi != 0;
            let set = g.flags.iter().filter(|f| flags & 1 << f.bit != 0).count();
            let header = div()
                .id(("flag-group", gi))
                .mt(px(4.))
                .h(t.s(24.))
                .flex()
                .items_center()
                .gap(px(6.))
                .cursor_pointer()
                .text_size(t.small_size)
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(t.text_muted)
                .hover(|s| s.text_color(t.text))
                .child(
                    icon(if open { Icon::ChevronDown } else { Icon::ChevronRight })
                        .size(px(12.))
                        .text_color(t.text_faint),
                )
                .child(div().flex_1().child(g.name))
                .when(set > 0, |el| {
                    el.child(
                        div()
                            .px(px(6.))
                            .rounded_full()
                            .bg(t.accent)
                            .text_color(t.accent_text)
                            .child(set.to_string()),
                    )
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.flag_groups ^= 1 << gi;
                    cx.notify();
                }));
            col = col.child(header);
            if open {
                let mut body = div().pl(px(18.)).flex().flex_col();
                for fl in g.flags {
                    let mask = 1u32 << fl.bit;
                    let help = fl.help;
                    body = body.child(
                        checkbox(
                            ("flag", fl.bit as usize),
                            fl.label,
                            flags & mask != 0,
                            cx.listener(move |this, _, _, cx| this.toggle_flags(mask, cx)),
                            t,
                        )
                        .tooltip(move |_, cx| Tooltip::view(format!("{help} Bit {}.", fl.bit), cx)),
                    );
                }
                col = col.child(body);
            }
        }
        let unknown = unknown_bits(flags);
        col.child(hint(
            if unknown != 0 {
                format!("Flags {flags} ({flags:#x}); unnamed bits set: {unknown:#x}. Every change is one undo step.")
            } else {
                format!("Flags {flags} ({flags:#x}). Every change is one undo step.")
            },
            t,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bits_are_unique() {
        let mut seen = NO_COLLISION;
        for f in GROUPS.iter().flat_map(|g| g.flags) {
            assert_eq!(seen & 1 << f.bit, 0, "bit {} twice", f.bit);
            seen |= 1 << f.bit;
        }
        assert_eq!(unknown_bits(u32::MAX).count_ones(), 32 - seen.count_ones());
    }
}
