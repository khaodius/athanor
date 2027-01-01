//! The Audio tab, after CodeWalker's RelForm: the items of an audio game data file (`.rel`) by
//! name hash and type, and the selected item's fields. The format crate reads the index and each
//! item's bytes, not the typed fields, so the fields show as the item's 32-bit words.

use std::sync::Arc;

use athanor_formats::rel::RelFile;
use athanor_theme::{Theme, theme};
use gpui::{
    Context, IntoElement, Render, SharedString, Task, UniformListScrollHandle, Window, div,
    prelude::*, px, uniform_list,
};

use super::{Section, Source, same, sections_element, toolbar};
use crate::ui::widgets::{empty_state, thousands};

/// What a file's type number means.
pub fn kind_label(kind: u32) -> &'static str {
    match kind {
        4 => "Dat4 speech or config",
        10 => "Dat10 modular synth",
        15 => "Dat15 dynamic mixer",
        16 => "Dat16 curves",
        22 => "Dat22 categories",
        54 => "Dat54 sounds",
        149 => "Dat149 game data",
        150 => "Dat150 game data",
        151 => "Dat151 game data",
        _ => "audio data",
    }
}

const DAT54: &[&str] = &[
    "",
    "LoopingSound",
    "EnvelopeSound",
    "TwinLoopSound",
    "SpeechSound",
    "OnStopSound",
    "WrapperSound",
    "SequentialSound",
    "StreamingSound",
    "RetriggeredOverlappedSound",
    "CrossfadeSound",
    "CollapsingStereoSound",
    "SimpleSound",
    "MultitrackSound",
    "RandomizedSound",
    "EnvironmentSound",
    "DynamicEntitySound",
    "SequentialOverlapSound",
    "ModularSynthSound",
    "GranularSound",
    "DirectionalSound",
    "KineticSound",
    "SwitchSound",
    "VariableCurveSound",
    "VariablePrintValueSound",
    "VariableBlockSound",
    "IfSound",
    "MathOperationSound",
    "ParameterTransformSound",
    "FluctuatorSound",
    "AutomationSound",
    "ExternalStreamSound",
    "SoundSet",
    "AutomationNoteMapSound",
    "SoundSetList",
    "SoundHashList",
];

const DAT151: &[(u8, &str)] = &[
    (1, "VehicleCollisionSettings"),
    (2, "TrailerAudioSettings"),
    (3, "CarAudioSettings"),
    (4, "VehicleEngineAudioSettings"),
    (5, "CollisionMaterialSettings"),
    (6, "StaticEmitter"),
    (7, "EntityEmitter"),
    (8, "HeliAudioSettings"),
    (9, "MeleeCombatSettings"),
    (10, "SpeechContextSettings"),
    (11, "TriggeredSpeechContext"),
    (12, "SpeechContext"),
    (13, "SpeechContextVirtual"),
    (14, "SpeechParams"),
    (15, "SpeechContextList"),
    (16, "BoatAudioSettings"),
    (17, "WeaponSettings"),
    (18, "ShoeAudioSettings"),
    (22, "ModelPhysicsParams"),
    (23, "SkiAudioSettings"),
    (24, "RadioStationList"),
    (25, "RadioStationSettings"),
    (26, "RadioStationTrackList"),
    (27, "RadioTrackCategoryData"),
    (28, "ScannerCrimeReport"),
    (29, "PedRaceToPedVoiceGroup"),
    (30, "PedVoiceGroups"),
    (31, "FriendGroup"),
    (32, "StaticEmitterList"),
    (33, "ScriptedScannerLine"),
    (35, "ScannerSpecificLocation"),
    (36, "ScannerSpecificLocationList"),
    (37, "AmbientZone"),
    (38, "AmbientRule"),
    (39, "AmbientZoneList"),
    (40, "AmbientSlotMap"),
    (41, "AmbientBankMap"),
    (42, "EnvironmentRule"),
    (44, "InteriorSettings"),
    (45, "InteriorWeaponMetrics"),
    (46, "InteriorRoom"),
    (47, "DoorAudioSettings"),
    (48, "DoorTuningParams"),
    (49, "DoorList"),
    (50, "ItemAudioSettings"),
    (51, "ClimbingAudioSettings"),
    (52, "ModelAudioCollisionSettings"),
    (53, "TrainAudioSettings"),
    (54, "WeatherAudioSettings"),
    (55, "WeatherTypeAudioReference"),
    (56, "BicycleAudioSettings"),
    (57, "PlaneAudioSettings"),
    (59, "StemMix"),
    (62, "InteractiveMusicMood"),
    (63, "StartTrackAction"),
    (64, "StopTrackAction"),
    (65, "SetMoodAction"),
    (66, "MusicEvent"),
    (67, "StartOneShotAction"),
    (68, "StopOneShotAction"),
    (69, "BeatConstraint"),
    (70, "BarConstraint"),
    (71, "DirectionalAmbience"),
    (72, "GunfightConductorIntensitySettings"),
    (73, "AnimalParams"),
    (74, "AnimalVocalAnimTrigger"),
    (75, "ScannerVoiceParams"),
    (76, "ScannerVehicleParams"),
    (77, "AudioRoadInfo"),
    (78, "MicrophoneSettingsReference"),
    (79, "MicrophoneSettings"),
    (80, "CarRecordingAudioSettings"),
    (81, "CarRecordingList"),
    (82, "AnimalFootstepSettings"),
    (83, "AnimalFootstepReference"),
    (84, "ShoeList"),
    (85, "ClothAudioSettings"),
    (86, "ClothList"),
    (87, "ExplosionAudioSettings"),
    (88, "GranularEngineAudioSettings"),
    (90, "ShoreLinePoolAudioSettings"),
    (91, "ShoreLineLakeAudioSettings"),
    (92, "ShoreLineRiverAudioSettings"),
    (93, "ShoreLineOceanAudioSettings"),
    (94, "ShoreLineList"),
    (95, "RadioTrackSettings"),
    (96, "ModelFootStepTuning"),
    (98, "RadioDJSpeechAction"),
    (99, "SilenceConstraint"),
    (100, "ReflectionsSettings"),
    (101, "AlarmSettings"),
    (102, "FadeOutRadioAction"),
    (103, "FadeInRadioAction"),
    (104, "ForceRadioTrackAction"),
    (105, "SlowMoSettings"),
    (106, "PedScenarioAudioSettings"),
    (107, "PortalSettings"),
    (108, "ElectricEngineAudioSettings"),
    (109, "PlayerBreathingSettings"),
    (110, "PedWallaSpeechSettings"),
    (111, "AircraftWarningSettings"),
    (112, "PedWallaSpeechSettingsList"),
    (113, "CopDispatchInteractionSettings"),
    (114, "RadioTrackTextIDs"),
    (115, "RandomisedRadioEmitterSettings"),
    (116, "TennisVocalizationSettings"),
    (117, "DoorAudioSettingsLink"),
    (118, "SportsCarRevsSettings"),
    (119, "FoliageSettings"),
    (120, "ReplayRadioStationTrackList"),
    (121, "ModelAudioCollisionSettingsOverrideList"),
    (124, "GameObjectHashList"),
];

/// The item type's name, as CodeWalker's enums give it, for the file kinds it knows.
pub fn type_name(kind: u32, ty: u8) -> Option<&'static str> {
    let n = match kind {
        54 => DAT54.get(ty as usize).copied(),
        149..=151 => DAT151.iter().find(|e| e.0 == ty).map(|e| e.1),
        10 => [(1, "SynthPreset"), (3, "Synth")].iter().find(|e| e.0 == ty).map(|e| e.1),
        15 => [
            "Patch",
            "SceneState",
            "Scene",
            "Group",
            "GroupList",
            "DynamicMixModuleSettings",
            "SceneVariableModuleSettings",
            "SceneTransitionModuleSettings",
            "VehicleCollisionModuleSettings",
            "GroupMap",
        ]
        .get(ty as usize)
        .copied(),
        16 => [
            "",
            "ConstantCurve",
            "LinearCurve",
            "LinearDbCurve",
            "PiecewiseLinearCurve",
            "EqualPowerCurve",
            "ValueTableCurve",
            "ExponentialCurve",
            "DecayingExponentialCurve",
            "DecayingSquaredExponentialCurve",
            "SineCurve",
            "",
            "OneOverXSquaredCurve",
            "DefaultDistanceAttenuationCurve",
            "",
            "DistanceAttenuationValueTableCurve",
        ]
        .get(ty as usize)
        .copied(),
        22 if ty == 0 => Some("Category"),
        _ => None,
    };
    n.filter(|n| !n.is_empty())
}

/// The fields of one item: its header, then each 32-bit word as hex, integer and float.
pub fn item_fields(kind: u32, hash: u32, offset: u32, bytes: &[u8]) -> Vec<Section> {
    let ty = bytes.first().copied().unwrap_or(0);
    let mut head = Section::new("Item");
    head.row("Name hash", format!("0x{hash:08X}"));
    head.row(
        "Type",
        match type_name(kind, ty) {
            Some(n) => format!("{n} ({ty})"),
            None => ty.to_string(),
        },
    );
    if bytes.len() >= 4 {
        let w = u32::from_le_bytes(bytes[..4].try_into().unwrap());
        head.row("Name table offset", ((w >> 8) & 0xFF_FFFF).to_string());
    }
    head.row("Offset", format!("0x{offset:X}"));
    head.row("Length", format!("{} bytes", bytes.len()));
    let mut words = Section::new("Fields (32-bit words)");
    for (i, c) in bytes.chunks(4).enumerate().skip(1) {
        let at = i * 4;
        if c.len() < 4 {
            let hex: Vec<String> = c.iter().map(|b| format!("{b:02X}")).collect();
            words.row(format!("+0x{at:03X}"), hex.join(" "));
            continue;
        }
        let w = u32::from_le_bytes(c.try_into().unwrap());
        let fl = f32::from_bits(w);
        let float = if fl.is_finite() && (fl == 0.0 || (fl.abs() > 1e-6 && fl.abs() < 1e9)) {
            format!("{fl}")
        } else {
            "-".into()
        };
        words.row(format!("+0x{at:03X}"), format!("0x{w:08X}   {:<11}  {float}", w as i32));
    }
    vec![head, words]
}

struct Item {
    hash: u32,
    ty: u8,
    offset: u32,
    len: u32,
}

struct Loaded {
    rel: RelFile,
    items: Vec<Item>,
}

pub struct RelView {
    source: Option<Arc<Source>>,
    loaded: Option<Result<Arc<Loaded>, String>>,
    task: Option<Task<()>>,
    selected: Option<usize>,
    details: Vec<Section>,
    scroll: UniformListScrollHandle,
}

impl RelView {
    pub fn new(_cx: &mut Context<Self>) -> Self {
        Self {
            source: None,
            loaded: None,
            task: None,
            selected: None,
            details: Vec::new(),
            scroll: UniformListScrollHandle::new(),
        }
    }

    pub fn release(&mut self, cx: &mut Context<Self>) {
        self.source = None;
        self.loaded = None;
        self.task = None;
        self.selected = None;
        self.details.clear();
        cx.notify();
    }

    pub fn load(&mut self, s: Arc<Source>, cx: &mut Context<Self>) {
        if same(&self.source, &s) {
            return;
        }
        self.source = Some(s.clone());
        self.loaded = None;
        self.selected = None;
        self.details.clear();
        let job = cx.background_executor().spawn(async move {
            let rel = RelFile::parse(&s.data).ok_or_else(|| {
                "This audio file is indexed by strings (the audio config), or is not one the \
                 reader knows."
                    .to_string()
            })?;
            let items = rel
                .index
                .iter()
                .map(|&(hash, offset, len)| Item {
                    hash,
                    ty: rel.data.get(offset as usize).copied().unwrap_or(0),
                    offset,
                    len,
                })
                .collect();
            Ok(Arc::new(Loaded { rel, items }))
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            let r = job.await;
            let _ = this.update(cx, |this, cx| {
                this.loaded = Some(r);
                this.task = None;
                if this
                    .loaded
                    .as_ref()
                    .is_some_and(|l| l.as_ref().is_ok_and(|l| !l.items.is_empty()))
                {
                    this.select(0, cx);
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn select(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(Ok(l)) = &self.loaded else { return };
        let Some(it) = l.items.get(i) else { return };
        let start = it.offset as usize;
        let bytes = l.rel.data.get(start..start + it.len as usize).unwrap_or(&[]);
        self.details = item_fields(l.rel.kind, it.hash, it.offset, bytes);
        self.selected = Some(i);
        cx.notify();
    }

    fn rows(
        &self,
        range: std::ops::Range<usize>,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let Some(Ok(l)) = &self.loaded else { return Vec::new() };
        range
            .filter_map(|i| {
                let it = l.items.get(i)?;
                let on = self.selected == Some(i);
                let ty = match type_name(l.rel.kind, it.ty) {
                    Some(n) => n.to_string(),
                    None => format!("type {}", it.ty),
                };
                Some(
                    div()
                        .id(("rel-item", i))
                        .h(t.row_height)
                        .px(px(8.))
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .whitespace_nowrap()
                        .cursor_pointer()
                        .when(t.zebra && i % 2 == 1, |el| el.bg(t.surface_alt))
                        .when(on, |el| el.bg(t.selected))
                        .when(!on, |el| el.hover(|s| s.bg(t.hover)))
                        .child(
                            div()
                                .flex_none()
                                .font_family(t.mono_font.clone())
                                .text_size(t.mono_size)
                                .text_color(t.text)
                                .child(format!("{:08X}", it.hash)),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .text_size(t.small_size)
                                .text_color(t.text_muted)
                                .child(SharedString::from(ty)),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| this.select(i, cx)))
                        .into_any_element(),
                )
            })
            .collect()
    }
}

impl Render for RelView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx).clone();
        let l = match &self.loaded {
            None => return empty_state("Reading items…", None, &t).into_any_element(),
            Some(Err(e)) => {
                return empty_state("No items", Some(SharedString::from(e.clone())), &t)
                    .into_any_element();
            }
            Some(Ok(l)) => l.clone(),
        };
        let tt = t.clone();
        let list = uniform_list(
            "rel-items",
            l.items.len(),
            cx.processor(move |this, range, _, cx| this.rows(range, &tt, cx)),
        )
        .track_scroll(&self.scroll)
        .size_full();
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                toolbar(&t).child(div().text_color(t.text).child(kind_label(l.rel.kind))).child(
                    div()
                        .text_color(t.text_faint)
                        .child(format!("{} items", thousands(l.items.len() as u64))),
                ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(
                        div()
                            .w(px(300.))
                            .flex_none()
                            .h_full()
                            .border_r_1()
                            .border_color(t.border)
                            .child(list),
                    )
                    .child(div().flex_1().min_w_0().h_full().child(sections_element(
                        "rel-fields",
                        &self.details,
                        &t,
                    ))),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_names() {
        assert_eq!(type_name(151, 3), Some("CarAudioSettings"));
        assert_eq!(type_name(54, 12), Some("SimpleSound"));
        assert_eq!(type_name(16, 11), None);
        assert_eq!(type_name(151, 200), None);
    }

    #[test]
    fn fields_from_words() {
        let mut b = vec![3u8, 0x10, 0, 0];
        b.extend(1.0f32.to_bits().to_le_bytes());
        b.extend([1, 2]);
        let s = item_fields(151, 0xAABB_CCDD, 0x40, &b);
        assert_eq!(s[0].rows[1].1, "CarAudioSettings (3)");
        assert_eq!(s[0].rows[2].1, "16");
        assert!(s[1].rows[0].1.ends_with(" 1"));
        assert_eq!(s[1].rows[1].1, "01 02");
    }
}
