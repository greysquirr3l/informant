//! Informant: a replacement front-end for the `OpenSnitch` firewall daemon.
//!
//! Layout is hexagonal: `domain` is pure, `application` holds one module per
//! use case (port traits live inline in the handler), and `adapters` holds the
//! driving (`primary`) and driven (`secondary`) edges.

pub mod adapters;
pub mod application;
pub mod domain;
