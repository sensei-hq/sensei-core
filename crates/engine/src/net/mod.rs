//! Network policy shared by every outbound client that must reach only the public
//! internet: a DNS resolver ([`resolver`]) that enforces the model's address
//! rule (`sensei_model::net::addr`).

pub mod resolver;
