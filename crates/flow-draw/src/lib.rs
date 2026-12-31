//! Drawing for everything that people see: shapes, letters and the colours of the theme.
//! It fills normal memory. [`surface`] brings that to a window, and the client puts it over
//! its video in its own way.

pub mod about;
pub mod canvas;
pub mod pen;
pub mod surface;
pub mod theme;
