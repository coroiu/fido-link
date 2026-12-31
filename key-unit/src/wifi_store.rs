//! The `WiFi` network in NVS, one record in its own namespace. Not encrypted.
//! Removing it only marks the entry: the bytes stay in flash until the
//! partition is erased, which forgetting the dongle does
//! ([`crate::pairing_store`]).

use bridge_core::companion::Wifi;
use esp_idf_svc::nvs::{EspDefaultNvs, EspDefaultNvsPartition};
use esp_idf_svc::sys::EspError;
use key_unit_logic::wifi::{self, RECORD_LEN};
use log::warn;

pub const NAMESPACE: &str = "wifi";
pub const KEY: &str = "net";

pub struct WifiStore(EspDefaultNvs);

impl WifiStore {
    pub fn open(partition: EspDefaultNvsPartition) -> Option<Self> {
        EspDefaultNvs::new(partition, NAMESPACE, true)
            .map_err(|e| warn!("WiFi storage: {e}"))
            .ok()
            .map(Self)
    }

    /// `None` also if it cannot be read.
    pub fn load(&self) -> Option<Wifi> {
        let mut record = [0; RECORD_LEN];
        let record = self
            .0
            .get_blob(KEY, &mut record)
            .map_err(|e| warn!("WiFi storage: {e}"))
            .ok()??;
        let network = wifi::decode(record);
        if network.is_none() {
            warn!("WiFi storage: bad record");
        }
        network
    }

    /// Stores the network, or with `None` removes it. Committed on return.
    pub fn save(&self, network: Option<&Wifi>) -> Result<(), EspError> {
        match network {
            Some(network) => {
                let mut record = [0; RECORD_LEN];
                self.0.set_blob(KEY, wifi::encode(network, &mut record))
            }
            // A key that is not there is no error.
            None => self.0.remove(KEY).map(|_| ()),
        }
    }
}
