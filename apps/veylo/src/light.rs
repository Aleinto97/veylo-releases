//! The lamp: the one colour the interface borrows. A film lends its own (see
//! `art::Scene::lamp`); this is the warm grey used when no film is on stage.

pub const LAMP: egui::Color32 = egui::Color32::from_rgb(0xD8, 0xD4, 0xCE);
