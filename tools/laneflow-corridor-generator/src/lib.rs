mod compile;
mod config;
mod error;
mod generator;

use std::path::{Path, PathBuf};

pub use config::{CorridorConfig, ENDPOINT_CLEARANCE_METERS, MIN_SPAWN_SLOT_COUNT};
pub use error::Error;
use error::IoResultExt;
pub use generator::{GeneratedScenario, ScenarioCounts, generate};
pub use laneflow_scenario::signalized_corridor::{
    CorridorCatalog, PortalCatalogEntry, PortalLaneCatalogEntry, RouteCatalogEntry,
    SpawnSlotCatalogEntry, WeightedRouteChoiceCatalogEntry,
};

#[derive(Clone, Debug)]
pub struct OutputPaths {
    pub catalog: PathBuf,
    pub lfca: PathBuf,
    pub lfps: PathBuf,
}

pub fn load_config(path: &Path) -> Result<CorridorConfig, Error> {
    let input = std::fs::read_to_string(path).at(path)?;
    CorridorConfig::parse(&input)
}

pub fn output_paths(config_path: &Path, config: &CorridorConfig) -> OutputPaths {
    let config_directory = config_path.parent().unwrap_or_else(|| Path::new("."));
    let directory = config_directory.join(&config.output.directory);
    OutputPaths {
        catalog: directory.join(&config.output.catalog_file_name),
        lfca: directory.join(&config.output.lfca_file_name),
        lfps: directory
            .join(&config.output.lfca_file_name)
            .with_extension("lfps"),
    }
}

pub fn generate_files(config_path: &Path) -> Result<ScenarioCounts, Error> {
    let config = load_config(config_path)?;
    let generated = generate(&config)?;
    let paths = output_paths(config_path, &config);
    if paths.lfps == paths.catalog || paths.lfps == paths.lfca || paths.lfps == config_path {
        return Err(Error::Config("LFPS 输出路径冲突".into()));
    }
    let parent = paths
        .catalog
        .parent()
        .expect("joined output file always has a parent");
    std::fs::create_dir_all(parent).at(parent)?;
    write(&paths.catalog, generated.catalog_bytes())?;
    write(&paths.lfca, generated.lfca_bytes())?;
    write(&paths.lfps, generated.lfps_bytes())?;
    Ok(generated.counts())
}

pub fn check_files(config_path: &Path) -> Result<ScenarioCounts, Error> {
    let config = load_config(config_path)?;
    let generated = generate(&config)?;
    let paths = output_paths(config_path, &config);
    compare(&paths.catalog, generated.catalog_bytes())?;
    compare(&paths.lfca, generated.lfca_bytes())?;
    compare(&paths.lfps, generated.lfps_bytes())?;
    Ok(generated.counts())
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    std::fs::write(path, bytes).at(path)
}

fn compare(path: &Path, expected: &[u8]) -> Result<(), Error> {
    let actual = std::fs::read(path).at(path)?;
    if actual == expected {
        return Ok(());
    }
    let detail = actual
        .iter()
        .zip(expected)
        .position(|(actual, expected)| actual != expected)
        .map_or_else(
            || {
                format!(
                    "byte lengths differ (checked-in {}, generated {})",
                    actual.len(),
                    expected.len()
                )
            },
            |index| {
                format!(
                    "first difference at byte {index} (checked-in {}, generated {})",
                    actual[index], expected[index]
                )
            },
        );
    Err(Error::OutputMismatch {
        path: path.to_owned(),
        detail,
    })
}
