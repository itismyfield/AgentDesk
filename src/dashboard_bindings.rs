use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};
use ts_rs::{Config, TS, TypeVisitor};

struct Bindings {
    config: Config,
    declarations: BTreeMap<String, String>,
    roots: BTreeSet<String>,
}

impl Bindings {
    fn root<T: TS + 'static>(&mut self) {
        self.roots.insert(T::ident(&self.config));
        self.visit::<T>();
    }
}

impl TypeVisitor for Bindings {
    fn visit<T: TS + 'static + ?Sized>(&mut self) {
        if T::output_path().is_none() {
            return;
        }
        let name = T::ident(&self.config);
        if self.declarations.contains_key(&name) {
            return;
        }
        let declaration = T::decl(&self.config);
        let mut wire = String::new();
        let mut rest = declaration.as_str();
        while let Some((prefix, doc)) = rest.split_once("/**") {
            wire.push_str(prefix.trim_end_matches('\n'));
            rest = doc.split_once("*/").unwrap().1.trim_start();
        }
        wire.push_str(rest);
        if name != "JsonValue" {
            wire.insert_str(0, "export ");
        }
        self.declarations.insert(name, wire);
        T::visit_dependencies(self);
    }
}

#[test]
fn dashboard_response_types_match_committed() {
    let mut bindings = Bindings {
        config: Config::default().with_large_int("number"),
        declarations: BTreeMap::new(),
        roots: BTreeSet::new(),
    };
    let (basename, registry) = register(&mut bindings);
    let cwd = std::env::current_dir().unwrap();
    let dir = cwd
        .ancestors()
        .chain(Path::new(env!("CARGO_MANIFEST_DIR")).ancestors())
        .map(|path| path.join("dashboard/src/api/generated"))
        .find(|path| path.is_dir())
        .unwrap();
    let mut declarations = bindings.declarations.into_values().collect::<Vec<_>>();
    let fields = bindings
        .roots
        .into_iter()
        .map(|name| format!("  {name}: {name};\n"))
        .collect::<String>();
    declarations.push(format!("export type {registry} = {{\n{fields}}};"));
    let expected = declarations.join("\n\n") + "\n";
    let path = dir.join(basename);
    if std::env::var_os("ADK_WRITE_DASHBOARD_TYPES").as_deref() == Some(std::ffi::OsStr::new("1")) {
        fs::write(path, expected).unwrap();
    } else {
        assert_eq!(
            fs::read_to_string(&path).unwrap_or_default(),
            expected,
            "{}: run bash scripts/generate-dashboard-types.sh",
            path.display()
        );
    }
}
