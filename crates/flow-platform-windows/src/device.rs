//! Switches the virtual display's device on and off.

use windows::{
    Win32::Devices::DeviceAndDriverInstallation::{
        CM_DEVNODE_STATUS_FLAGS, CM_DISABLE_PERSIST, CM_DRP_HARDWAREID, CM_Disable_DevNode,
        CM_Enable_DevNode, CM_GETIDLIST_FILTER_ENUMERATOR, CM_GETIDLIST_FILTER_PRESENT,
        CM_Get_DevNode_Registry_PropertyW, CM_Get_DevNode_Status, CM_Get_Device_ID_List_SizeW,
        CM_Get_Device_ID_ListW, CM_LOCATE_DEVNODE_NORMAL, CM_Locate_DevNodeW, CM_PROB,
        CM_PROB_DISABLED, CONFIGRET, CR_ACCESS_DENIED, CR_SUCCESS, DN_HAS_PROBLEM,
    },
    core::{PCWSTR, w},
};

use crate::Error;

/// The hardware ID of Virtual Display Driver.
const HARDWARE_ID: &str = r"Root\MttVDD";

/// The installed virtual display, on or off.
pub struct Device {
    node: u32,
}

impl Device {
    pub fn find() -> Result<Self, Error> {
        let flags = CM_GETIDLIST_FILTER_ENUMERATOR | CM_GETIDLIST_FILTER_PRESENT;
        let mut length = 0;
        // SAFETY: `length` is valid for writing, and the filter is a constant string.
        let result = unsafe { CM_Get_Device_ID_List_SizeW(&mut length, w!("ROOT"), flags) };
        check("find", result)?;
        let mut ids = vec![0; length as usize];
        // SAFETY: the binding passes the length of `ids` along with it.
        let result = unsafe { CM_Get_Device_ID_ListW(w!("ROOT"), &mut ids, flags) };
        check("find", result)?;
        for id in strings(&ids) {
            let id: Vec<u16> = id.encode_utf16().chain([0]).collect();
            let mut node = 0;
            // SAFETY: `node` is valid for writing, and `id` ends in a zero.
            let result = unsafe {
                CM_Locate_DevNodeW(&mut node, PCWSTR(id.as_ptr()), CM_LOCATE_DEVNODE_NORMAL)
            };
            if result == CR_SUCCESS && has_our_hardware_id(node) {
                return Ok(Self { node });
            }
        }
        Err(Error::NoDriver)
    }

    pub fn is_on(&self) -> Result<bool, Error> {
        let mut status = CM_DEVNODE_STATUS_FLAGS(0);
        let mut problem = CM_PROB(0);
        // SAFETY: both are valid for writing.
        let result = unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, self.node, 0) };
        check("read", result)?;
        Ok(status.0 & DN_HAS_PROBLEM.0 == 0 || problem != CM_PROB_DISABLED)
    }

    pub fn switch_on(&self) -> Result<(), Error> {
        // SAFETY: takes no pointers.
        check("switch on", unsafe { CM_Enable_DevNode(self.node, 0) })
    }

    /// Switches the device off. It stays off after a restart of Windows.
    pub fn switch_off(&self) -> Result<(), Error> {
        // SAFETY: takes no pointers.
        check("switch off", unsafe {
            CM_Disable_DevNode(self.node, CM_DISABLE_PERSIST)
        })
    }
}

fn has_our_hardware_id(node: u32) -> bool {
    let mut buffer = [0u16; 512];
    let mut bytes = size_of_val(&buffer) as u32;
    // SAFETY: `bytes` holds the size of `buffer`, and nothing more is written.
    let result = unsafe {
        CM_Get_DevNode_Registry_PropertyW(
            node,
            CM_DRP_HARDWAREID,
            None,
            Some(buffer.as_mut_ptr().cast()),
            &mut bytes,
            0,
        )
    };
    result == CR_SUCCESS && strings(&buffer).any(|id| id.eq_ignore_ascii_case(HARDWARE_ID))
}

/// Splits a Windows list of strings, each of which ends in a zero.
fn strings(list: &[u16]) -> impl Iterator<Item = String> {
    list.split(|c| *c == 0)
        .take_while(|s| !s.is_empty())
        .map(String::from_utf16_lossy)
}

fn check(what: &'static str, result: CONFIGRET) -> Result<(), Error> {
    match result {
        CR_SUCCESS => Ok(()),
        CR_ACCESS_DENIED => Err(Error::NotAdministrator),
        other => Err(Error::Device(what, other.0)),
    }
}
