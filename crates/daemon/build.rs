//! [Claude] Downloads the scripts that turn a page into Markdown (Mozilla Readability, Turndown and its plugin for
//! [Claude] GitHub-flavored Markdown) from the npm registry, at pinned versions, checks each package against its SHA-512,
//! [Claude] and puts the one file of each that the program needs into the output folder of the build, where `page.rs`
//! [Claude] includes it.

use base64::Engine as _;
use sha2::{Digest, Sha512};
use std::env;
use std::fs;
use std::io::Read as _;
use std::path::Path;

/// [Claude] Represents one npm package: its address, its SHA-512 as npm gives it (`dist.integrity`), the file taken from
/// [Claude] it and the name that file gets in the output folder.
struct Package {
    tarball: &'static str,
    integrity: &'static str,
    file: &'static str,
    output: &'static str,
}

const PACKAGES: &[Package] = &[
    Package {
        tarball: "https://registry.npmjs.org/@mozilla/readability/-/readability-0.6.0.tgz",
        integrity: "sha512-juG5VWh4qAivzTAeMzvY9xs9HY5rAcr2E4I7tiSSCokRFi7XIZCAu92ZkSTsIj1OPceCifL3cpfteP3pDT9/QQ==",
        file: "package/Readability.js",
        output: "readability.js",
    },
    Package {
        tarball: "https://registry.npmjs.org/turndown/-/turndown-7.2.5.tgz",
        integrity: "sha512-EKZvCCFHh8sWttpAMs10U6niZFJ2cpz8LkCPlylxoG4JcHF50J7EHnnBW3AY1qXtUMu7kDjCp7dnggB1sIbqEQ==",
        file: "package/dist/turndown.js",
        output: "turndown.js",
    },
    Package {
        tarball: "https://registry.npmjs.org/turndown-plugin-gfm/-/turndown-plugin-gfm-1.0.2.tgz",
        integrity: "sha512-vwz9tfvF7XN/jE0dGoBei3FXWuvll78ohzCZQuOb+ZjWrs3a0XhQVomJEb2Qh4VHTPNRO4GPZh0V7VRbiWwkRg==",
        file: "package/dist/turndown-plugin-gfm.js",
        output: "turndown-plugin-gfm.js",
    },
];

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    let out_dir = env::var_os("OUT_DIR").expect("cargo sets OUT_DIR for build scripts");
    for package in PACKAGES {
        let output = Path::new(&out_dir).join(package.output);
        // [Claude] Skip a package whose file is already there, because the output folder is kept between builds of the
        // [Claude] same build script, and its file was checked when it was written.
        if output.exists() {
            continue;
        }
        let tarball = download(package.tarball);
        check(package, &tarball);
        fs::write(&output, extract(package, &tarball))
            .unwrap_or_else(|e| panic!("{} can't be written: {e}", output.display()));
    }
}

fn download(address: &str) -> Vec<u8> {
    let mut body = Vec::new();
    ureq::get(address)
        .call()
        .unwrap_or_else(|e| panic!("{address} can't be downloaded: {e}"))
        .into_body()
        .into_reader()
        .read_to_end(&mut body)
        .unwrap_or_else(|e| panic!("{address} can't be read: {e}"));
    body
}

fn check(package: &Package, tarball: &[u8]) {
    let expected = package.integrity.strip_prefix("sha512-").expect("the integrity of a package is a SHA-512");
    let actual = base64::engine::general_purpose::STANDARD.encode(Sha512::digest(tarball));
    assert_eq!(actual, expected, "{} does not match its pinned SHA-512", package.tarball);
}

fn extract(package: &Package, tarball: &[u8]) -> Vec<u8> {
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(tarball));
    for entry in archive.entries().expect("an npm package is a gzipped tar archive") {
        let mut entry = entry.expect("an entry of the package can be read");
        if entry.path().is_ok_and(|p| p == Path::new(package.file)) {
            let mut contents = Vec::new();
            entry.read_to_end(&mut contents).expect("the file of the package can be read");
            return contents;
        }
    }
    panic!("{} holds no {}", package.tarball, package.file)
}
