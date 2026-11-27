//! Case- and diacritic-insensitive folding for text rules.
//!
//! The same folding as library search (see `lime_search::fold`): lower
//! case, Latin diacritics stripped ("Beyoncé" → "beyonce", "Straße" →
//! "strasse"), full-width forms to ASCII. Used on both sides of every text
//! comparison.
pub use lime_search::fold;
