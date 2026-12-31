#![doc = include_str!("../README.md")]

mod catalog;
mod download;
mod error;
mod install;
mod launch;
mod login;
mod preference;

pub use {
    catalog::{Agent, Catalog, Entry},
    download::{Arch, Download, Layout, Libc, Target},
    error::{Error, Result},
    install::{Adapter, Binary, Npm, Package, Recipe},
    launch::{Command, Programs},
    login::{Input, Method},
    preference::{Selection, select_agent},
};
