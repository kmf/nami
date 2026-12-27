//! What's in an image as SPDX 2.3: each store path, its hash and what it depends on, which nami
//! knows exactly. What an app brought of its own (npm, PyPI, crates) is its lock file's to say.

use serde_json::{json, Value};

use super::contents::Contents;
use super::oci::{processor, time, Image};

pub fn spdx(c: &Contents, image: &Image) -> Value {
    let id = |base: &str| format!("SPDXRef-{}", base.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' { c } else { '-' }).collect::<String>());
    let mut packages = vec![json!({
        "SPDXID": "SPDXRef-image",
        "name": c.name,
        "versionInfo": c.version.clone().unwrap_or_default(),
        "downloadLocation": "NOASSERTION",
        "filesAnalyzed": false,
        "primaryPackagePurpose": "CONTAINER",
        "checksums": [{ "algorithm": "SHA256", "checksumValue": image.manifest.digest.trim_start_matches("sha256:") }],
    })];
    let mut relations = vec![json!({ "spdxElementId": "SPDXRef-DOCUMENT", "relationshipType": "DESCRIBES", "relatedSpdxElement": "SPDXRef-image" })];
    for p in &c.packages {
        let (name, version) = crate::tell::name_version(p.name());
        packages.push(json!({
            "SPDXID": id(&p.base),
            "name": name,
            "versionInfo": version,
            "downloadLocation": "NOASSERTION",
            "filesAnalyzed": false,
            "licenseConcluded": "NOASSERTION",
            "licenseDeclared": "NOASSERTION",
            // (Its content's, as the store has it: a NAR's.)
            "comment": format!("/nix/store/{} {}{}", p.base, p.nar_hash, p.license.as_ref().map(|l| format!(" · nixpkgs' licence: {l}")).unwrap_or_default()),
        }));
        relations.push(json!({ "spdxElementId": "SPDXRef-image", "relationshipType": "CONTAINS", "relatedSpdxElement": id(&p.base) }));
        for r in p.references.iter().filter(|r| c.packages.iter().any(|p| p.base == **r)) {
            relations.push(json!({ "spdxElementId": id(&p.base), "relationshipType": "DEPENDS_ON", "relatedSpdxElement": id(r) }));
        }
    }
    json!({
        "spdxVersion": "SPDX-2.3",
        "dataLicense": "CC0-1.0",
        "SPDXID": "SPDXRef-DOCUMENT",
        "name": format!("{}-{}", c.name, processor(c.system)),
        "documentNamespace": format!("https://spdx.org/spdxdocs/{}-{}", c.name, image.manifest.digest.trim_start_matches("sha256:")),
        "creationInfo": { "created": time(c.made), "creators": [format!("Tool: nami-{}", env!("CARGO_PKG_VERSION"))] },
        "packages": packages,
        "relationships": relations,
    })
}
