//! `delete_readiness` on the members of exported JavaScript and TypeScript types.
//!
//! A public member of an exported class, interface or object is part of the module's published
//! surface: a consumer outside the repository calls `new Widget().render()` or reads
//! `config.port` without naming anything this repository indexes. Deleting it keeps the
//! repository building and breaks that consumer, so it caps at `UNPROVEN` with the reason an
//! exported function already gets. A `private` member, and every member of a type the module
//! does not export, keep their answer.

use blazingly_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use weavatrix_rust::Weavatrix;
use weavatrix_rust_refactor::operations::RefactorSession;

const PACKAGE: (&str, &str) = (
    "package.json",
    "{\"name\":\"fixture\",\"version\":\"0.0.0\",\"type\":\"module\"}\n",
);

fn repository(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root =
        std::env::temp_dir().join(format!("wvxr-ready-members-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    for (path, contents) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("directories");
        fs::write(full, contents).expect("source");
    }
    root
}

fn readiness(root: &Path, symbol: &str) -> Value {
    let engine = Weavatrix::open(root).expect("repository opens");
    RefactorSession::read_only()
        .call(
            engine.state(),
            "delete_readiness",
            &json!({"symbol": symbol}),
        )
        .expect("declared tool")
}

fn text<'value>(value: &'value Value, key: &str) -> &'value str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// The verdict as a string: `"true"`, `"false"` or `"UNPROVEN"`.
fn safe(answer: &Value) -> String {
    match answer.get("safe") {
        Some(value) if value.as_bool() == Some(true) => "true".to_owned(),
        Some(value) if value.as_bool() == Some(false) => "false".to_owned(),
        Some(value) => value.as_str().unwrap_or("?").to_owned(),
        None => "missing".to_owned(),
    }
}

fn external_consumers(answer: &Value) -> String {
    answer
        .get("unknownDynamicUsages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|signal| text(signal, "signal") == "EXTERNAL_CONSUMERS")
        .map(|signal| text(signal, "status").to_owned())
        .unwrap_or_default()
}

/// The member is published: `UNPROVEN` for its exported type, never `safe: true`.
fn assert_published(root: &Path, symbol: &str, owner: &str) {
    let answer = readiness(root, symbol);
    assert_eq!(text(&answer, "status"), "OK", "{symbol}: {answer:?}");
    assert_eq!(text(&answer, "verdict"), "REVIEW_REQUIRED", "{answer:?}");
    assert_eq!(safe(&answer), "UNPROVEN", "{symbol}: {answer:?}");
    assert_eq!(
        text(&answer, "confidence"),
        "medium",
        "{symbol}: {answer:?}"
    );
    let reason = text(&answer, "reason");
    assert!(
        reason.contains("consumers outside it are invisible") && reason.contains(owner),
        "{symbol}: the reason names the exported owner `{owner}`: {answer:?}"
    );
    assert_eq!(
        external_consumers(&answer),
        "NOT_POSSIBLE_FROM_REPOSITORY_GRAPH",
        "{symbol}: {answer:?}"
    );
}

/// The member is not published: its answer is the private one.
fn assert_private(root: &Path, symbol: &str) {
    let answer = readiness(root, symbol);
    assert_eq!(text(&answer, "status"), "OK", "{symbol}: {answer:?}");
    assert_eq!(safe(&answer), "true", "{symbol}: {answer:?}");
    assert_eq!(text(&answer, "confidence"), "high", "{symbol}: {answer:?}");
    assert_eq!(
        external_consumers(&answer),
        "NOT_APPLICABLE_INTERNAL",
        "{symbol}: {answer:?}"
    );
}

const TYPESCRIPT: &str = "export class CfPubM {\n  cfPubMethod() {\n    return 1\n  }\n\n  public cfExplicitPub() {\n    return 2\n  }\n\n  static cfStaticPub() {\n    return 3\n  }\n\n  protected cfProt() {\n    return 4\n  }\n\n  private cfPrivMethod() {\n    return 5\n  }\n\n  cfField = 1\n}\n\nexport interface CfI2 {\n  cfProp2: string\n}\n\nclass CfLocalTs {\n  cfLocalMethod() {\n    return 6\n  }\n}\n\nclass CfListed {\n  cfListedM() {\n    return 7\n  }\n}\n\nclass CfRen {\n  cfRenM() {\n    return 8\n  }\n}\n\nexport { CfListed, CfRen as CfRenamed }\n\nexport function cfTopExported() {\n  return 9\n}\n\nfunction cfTopLocal() {\n  return 10\n}\n";

#[test]
fn public_members_of_an_exported_typescript_class_or_interface_cap_at_unproven() {
    let root = repository("ts", &[PACKAGE, ("src/pub.ts", TYPESCRIPT)]);
    for symbol in [
        "cfPubMethod",
        "cfExplicitPub",
        "cfStaticPub",
        "cfProt",
        "cfField",
    ] {
        assert_published(&root, &format!("src/pub.ts#{symbol}"), "CfPubM");
    }
    assert_published(&root, "src/pub.ts#cfProp2", "CfI2");
    assert_published(&root, "src/pub.ts#cfListedM", "CfListed");
    assert_published(&root, "src/pub.ts#cfRenM", "CfRen");
    let top = readiness(&root, "src/pub.ts#cfTopExported");
    assert_eq!(safe(&top), "UNPROVEN", "{top:?}");
    for symbol in ["cfPrivMethod", "cfLocalMethod", "cfTopLocal"] {
        assert_private(&root, &format!("src/pub.ts#{symbol}"));
    }
}

#[test]
fn the_same_holds_in_a_crlf_file() {
    let crlf = TYPESCRIPT.replace('\n', "\r\n");
    let root = repository("ts-crlf", &[PACKAGE, ("src/pub.ts", &crlf)]);
    assert_published(&root, "src/pub.ts#cfPubMethod", "CfPubM");
    assert_published(&root, "src/pub.ts#cfField", "CfPubM");
    assert_published(&root, "src/pub.ts#cfRenM", "CfRen");
    assert_private(&root, "src/pub.ts#cfPrivMethod");
    assert_private(&root, "src/pub.ts#cfLocalMethod");
}

#[test]
fn default_exports_decorated_abstract_and_namespaced_classes_publish_their_members() {
    let root = repository(
        "ts-forms",
        &[
            PACKAGE,
            (
                "src/def.ts",
                "export default class CfDefT {\n  cfDefTM() {\n    return 1\n  }\n}\n",
            ),
            (
                "src/later.ts",
                "class CfLater {\n  cfLaterM() {\n    return 1\n  }\n}\n\nexport default CfLater\n",
            ),
            (
                "src/deco.ts",
                "declare function Dec(options: object): ClassDecorator\n\n@Dec({ a: 1 })\nexport class CfDecorated {\n  cfDecM() {\n    return 1\n  }\n}\n",
            ),
            (
                "src/abs.ts",
                "export abstract class CfAbs {\n  cfAbsM(): number {\n    return 1\n  }\n\n  private cfAbsPriv(): number {\n    return 2\n  }\n}\n",
            ),
            (
                "src/ns.ts",
                "export namespace CfNs {\n  export class CfInNs {\n    cfInNsM() {\n      return 1\n    }\n  }\n}\n",
            ),
        ],
    );
    assert_published(&root, "src/def.ts#cfDefTM", "CfDefT");
    assert_published(&root, "src/later.ts#cfLaterM", "CfLater");
    assert_published(&root, "src/deco.ts#cfDecM", "CfDecorated");
    assert_published(&root, "src/abs.ts#cfAbsM", "CfAbs");
    assert_published(&root, "src/ns.ts#cfInNsM", "CfInNs");
    assert_private(&root, "src/abs.ts#cfAbsPriv");
}

#[test]
fn members_of_an_exported_object_publish_through_nested_objects() {
    let root = repository(
        "ts-object",
        &[
            PACKAGE,
            (
                "src/obj.ts",
                "export const cfApi = {\n  cfApiM() {\n    return 1\n  },\n  cfNested: {\n    cfNestM() {\n      return 2\n    },\n  },\n}\n",
            ),
        ],
    );
    assert_published(&root, "src/obj.ts#cfApiM", "cfApi");
    assert_published(&root, "src/obj.ts#cfNestM", "cfApi");
}

#[test]
fn javascript_modules_publish_exported_class_members_in_every_export_form() {
    let root = repository(
        "js",
        &[
            PACKAGE,
            (
                "src/pub.mjs",
                "export class CfPubJ {\n  cfPubJ() {\n    return 1\n  }\n}\n\nexport default class CfDefJ {\n  cfDefJ() {\n    return 2\n  }\n}\n\nclass CfListJ {\n  cfListJ() {\n    return 3\n  }\n}\n\nexport { CfListJ }\n\nclass CfLocalJ {\n  cfLocalJ() {\n    return 4\n  }\n}\n",
            ),
            (
                "src/whole.cjs",
                "class CfCjsA {\n  cfCjsAM() {\n    return 1\n  }\n}\n\nmodule.exports = CfCjsA\n",
            ),
            (
                "src/members.cjs",
                "class CfCjsB {\n  cfCjsBM() {\n    return 1\n  }\n}\n\nclass CfCjsC {\n  cfCjsCM() {\n    return 2\n  }\n}\n\nclass CfCjsLocal {\n  cfCjsLocalM() {\n    return 3\n  }\n}\n\nmodule.exports.B = CfCjsB\nexports.C = CfCjsC\n",
            ),
            (
                "src/object.cjs",
                "class CfCjsD {\n  cfCjsDM() {\n    return 1\n  }\n}\n\nmodule.exports = { CfCjsD }\n",
            ),
        ],
    );
    assert_published(&root, "src/pub.mjs#cfPubJ", "CfPubJ");
    assert_published(&root, "src/pub.mjs#cfDefJ", "CfDefJ");
    assert_published(&root, "src/pub.mjs#cfListJ", "CfListJ");
    assert_published(&root, "src/whole.cjs#cfCjsAM", "CfCjsA");
    assert_published(&root, "src/members.cjs#cfCjsBM", "CfCjsB");
    assert_published(&root, "src/members.cjs#cfCjsCM", "CfCjsC");
    assert_published(&root, "src/object.cjs#cfCjsDM", "CfCjsD");
    assert_private(&root, "src/pub.mjs#cfLocalJ");
    assert_private(&root, "src/members.cjs#cfCjsLocalM");
}

#[test]
fn a_re_export_from_another_module_does_not_publish_a_local_namesake() {
    let root = repository(
        "ts-reexport",
        &[
            PACKAGE,
            (
                "src/inner.ts",
                "class CfInner {\n  cfInnerM() {\n    return 1\n  }\n}\n\nexport { CfInner as CfOuter }\n",
            ),
            (
                "src/shadow.ts",
                "class CfInner {\n  cfShadowM() {\n    return 2\n  }\n}\n\nexport { CfOuter } from './inner'\nexport type { CfInner as CfAlias } from './inner'\n",
            ),
        ],
    );
    assert_published(&root, "src/inner.ts#cfInnerM", "CfInner");
    assert_private(&root, "src/shadow.ts#cfShadowM");
}

#[test]
fn a_class_nested_in_a_function_is_not_published_by_the_function_export() {
    let root = repository(
        "ts-nested",
        &[
            PACKAGE,
            (
                "src/nested.ts",
                "export function cfMake() {\n  class CfHidden {\n    cfHiddenM() {\n      return 1\n    }\n  }\n  return CfHidden.name.length\n}\n",
            ),
        ],
    );
    let answer = readiness(&root, "src/nested.ts#cfHiddenM");
    assert_eq!(text(&answer, "status"), "OK", "{answer:?}");
    assert!(
        !text(&answer, "reason").contains("exported"),
        "a member of a local class is not published by the enclosing function's export: \
         {answer:?}"
    );
}

#[test]
fn an_object_an_identity_call_hands_back_is_the_exported_object() {
    let root = repository(
        "ts-identity",
        &[
            PACKAGE,
            (
                "src/frozen.ts",
                "export const cfFrozen = Object.freeze({\n  cfFrozenM() {\n    return 1\n  },\n})\n\nexport const cfConfig = defineConfig({\n  cfDefineM() {\n    return 2\n  },\n})\n\nconst cfLocalFrozen = Object.freeze({\n  cfLocalFrozenM() {\n    return 3\n  },\n})\n",
            ),
        ],
    );
    assert_published(&root, "src/frozen.ts#cfFrozenM", "cfFrozen");
    assert_published(&root, "src/frozen.ts#cfDefineM", "cfConfig");
    assert_private(&root, "src/frozen.ts#cfLocalFrozenM");
}
