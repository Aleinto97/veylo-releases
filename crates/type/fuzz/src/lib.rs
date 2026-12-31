//! What is asked of any bytes that say they are a typeface: that all Veylo does with one ends, and does no harm.

#[path = "../../tests/look/mod.rs"]
mod look;

pub fn typeface(data: &[u8]) {
    look::look(data.to_vec(), 0);
}
