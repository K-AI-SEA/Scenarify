use std::collections::HashMap;

/// Settings by name, ignoring case. From lowest to highest: the fixture's defaults, `GLOBAL_` environment variables,
/// unprefixed ones, then `DOTNET_` ones, the same layers the C# fixture and .NET services read.
#[derive(Clone, Debug)]
pub struct Config(HashMap<String, String>);

impl Config {
    pub(crate) fn from_environment(defaults: impl IntoIterator<Item = (String, String)>) -> Self {
        let environment =
            std::env::vars_os().filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)));
        Self::new(defaults, environment)
    }

    fn new(
        defaults: impl IntoIterator<Item = (String, String)>,
        environment: impl IntoIterator<Item = (String, String)>,
    ) -> Self {
        let mut values: HashMap<_, _> = defaults.into_iter().map(|(name, value)| (key(&name), value)).collect();
        let environment: Vec<_> = environment.into_iter().map(|(name, value)| (key(&name), value)).collect();
        for prefix in ["global_", "", "dotnet_"] {
            for (name, value) in &environment {
                if let Some(name) = name.strip_prefix(prefix) {
                    values.insert(name.to_owned(), value.clone());
                }
            }
        }
        Self(values)
    }

    /// A setting's value. Sections are joined with `:`, or `__` as in environment variables.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&str> {
        self.0.get(&key(name)).map(String::as_str)
    }
}

fn key(name: &str) -> String {
    name.replace("__", ":").to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(environment: &[(&str, &str)]) -> String {
        let pairs = |items: &[(&str, &str)]| items.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect::<Vec<_>>();
        Config::new(pairs(&[("Layer:Key", "default")]), pairs(environment)).get("layer__key").unwrap().to_owned()
    }

    #[test]
    fn layers_override_in_order_whatever_order_the_environment_lists_them() {
        assert_eq!(read(&[]), "default");
        assert_eq!(read(&[("GLOBAL_Layer__Key", "global")]), "global");
        assert_eq!(read(&[("Layer__Key", "plain"), ("GLOBAL_Layer__Key", "global")]), "plain");
        assert_eq!(read(&[("DOTNET_Layer__Key", "dotnet"), ("Layer__Key", "plain"), ("GLOBAL_Layer__Key", "global")]), "dotnet");
    }
}
