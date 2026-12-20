//! The addresses a phone can reach this PC on: the home network first, then
//! Netbird. Networks Windows calls public (a café's or an airport's Wi-Fi)
//! are left out: Legato takes no phone connections on them.

use std::net::Ipv4Addr;

use super::hub::address_kind;

/// Where phones may reach this PC right now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Found {
    /// Every usable private IPv4 address of an adapter that's up, on a
    /// network that isn't public, with its kind ("lan" or "netbird"), home
    /// network first. The listener takes connections on these only.
    pub addrs: Vec<(&'static str, Ipv4Addr)>,
    /// Addresses left out because their network is public.
    pub public: usize,
}

pub fn addresses() -> Found {
    let adapters = adapter_addresses();
    let private = if adapters.is_empty() {
        None
    } else {
        private_adapters()
    };
    sort(adapters, private.as_deref())
}

/// `private`: the adapters Windows knows to be on a private or domain
/// network, or `None` when Windows couldn't be asked.
fn sort(adapters: Vec<(String, Ipv4Addr)>, private: Option<&[String]>) -> Found {
    let mut found = Found::default();
    for (adapter, ip) in adapters {
        let Some(kind) = address_kind(ip) else {
            continue;
        };
        // A public address isn't offered: the listener turns away anyone
        // outside the local network and VPNs, and the phone refuses a link
        // that names one.
        if kind != "netbird" && !ip.is_private() {
            continue;
        }
        // Netbird is your own VPN, with its own access rules, whatever
        // Windows calls its adapter. A network Windows hasn't marked private
        // counts as public, as Windows treats one it hasn't identified.
        let on_private = private.is_some_and(|p| p.iter().any(|g| same_adapter(g, &adapter)));
        if kind != "netbird" && !on_private {
            found.public += 1;
            continue;
        }
        found.addrs.push((kind, ip));
    }
    found.addrs.sort_by_key(|(kind, ip)| (*kind != "lan", *ip));
    found.addrs.dedup();
    found
}

/// Adapter IDs compare without braces or case: Windows writes them as
/// "{6B29FC40-...}" in one place and without braces in another.
fn same_adapter(a: &str, b: &str) -> bool {
    let bare = |s: &str| {
        s.trim_matches(|c| c == '{' || c == '}')
            .to_ascii_uppercase()
    };
    bare(a) == bare(b)
}

/// The adapters Windows' Network List Manager places on a private or
/// domain network; `None` when it couldn't be asked.
#[cfg(windows)]
fn private_adapters() -> Option<Vec<String>> {
    // On a thread of its own, so the COM apartment is ours to choose
    // whichever thread asks.
    let asked = std::thread::spawn(|| {
        use windows::Win32::Networking::NetworkListManager::{
            INetworkConnection, INetworkListManager, NetworkListManager,
            NLM_NETWORK_CATEGORY_DOMAIN_AUTHENTICATED, NLM_NETWORK_CATEGORY_PRIVATE,
        };
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
        };
        // SAFETY: COM is initialised on this thread for the calls below and
        // uninitialised after them, once every interface has been dropped.
        unsafe {
            let init = CoInitializeEx(None, COINIT_MULTITHREADED);
            let result = (|| -> windows::core::Result<Vec<String>> {
                let nlm: INetworkListManager =
                    CoCreateInstance(&NetworkListManager, None, CLSCTX_ALL)?;
                let connections = nlm.GetNetworkConnections()?;
                let mut private = Vec::new();
                loop {
                    let mut item: [Option<INetworkConnection>; 1] = [None];
                    let mut fetched = 0u32;
                    if connections.Next(&mut item, Some(&mut fetched)).is_err() || fetched == 0 {
                        break;
                    }
                    let Some(connection) = item[0].take() else {
                        break;
                    };
                    let category = connection.GetNetwork()?.GetCategory()?;
                    if category == NLM_NETWORK_CATEGORY_PRIVATE
                        || category == NLM_NETWORK_CATEGORY_DOMAIN_AUTHENTICATED
                    {
                        private.push(format!("{:?}", connection.GetAdapterId()?));
                    }
                }
                Ok(private)
            })();
            if init.is_ok() {
                CoUninitialize();
            }
            result
        }
    })
    .join();
    match asked {
        Ok(Ok(private)) => Some(private),
        Ok(Err(e)) => {
            log::warn!("Couldn't ask Windows which networks are private: {e}");
            None
        }
        Err(_) => None,
    }
}

#[cfg(not(windows))]
fn private_adapters() -> Option<Vec<String>> {
    None
}

#[cfg(windows)]
fn adapter_addresses() -> Vec<(String, Ipv4Addr)> {
    use windows::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
        GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut size: u32 = 16 * 1024;
    let mut out = Vec::new();
    for _ in 0..3 {
        // u64s keep the buffer aligned for the structs inside it.
        let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
        let first = buffer.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH;
        // SAFETY: the buffer is `size` bytes; the call writes a linked list
        // inside it, read below while the buffer lives.
        let result =
            unsafe { GetAdaptersAddresses(AF_INET.0 as u32, flags, None, Some(first), &mut size) };
        const ERROR_BUFFER_OVERFLOW: u32 = 111;
        if result == ERROR_BUFFER_OVERFLOW {
            continue;
        }
        if result != 0 {
            log::warn!("Couldn't list network adapters: error {result}");
            return out;
        }
        let mut adapter = first as *const IP_ADAPTER_ADDRESSES_LH;
        unsafe {
            while let Some(a) = adapter.as_ref() {
                let name = a.FriendlyName.to_string().unwrap_or_default();
                let description = a.Description.to_string().unwrap_or_default();
                let id = a.AdapterName.to_string().unwrap_or_default();
                if a.OperStatus == IfOperStatusUp && !virtual_adapter(&name, &description) {
                    let mut unicast = a.FirstUnicastAddress;
                    while let Some(u) = unicast.as_ref() {
                        let sockaddr = u.Address.lpSockaddr;
                        if !sockaddr.is_null() && (*sockaddr).sa_family == AF_INET {
                            let v4 = &*(sockaddr as *const SOCKADDR_IN);
                            out.push((
                                id.clone(),
                                Ipv4Addr::from(u32::from_be(v4.sin_addr.S_un.S_addr)),
                            ));
                        }
                        unicast = u.Next;
                    }
                }
                adapter = a.Next;
            }
        }
        return out;
    }
    out
}

#[cfg(not(windows))]
fn adapter_addresses() -> Vec<(String, Ipv4Addr)> {
    Vec::new()
}

/// Adapters for virtual machines and containers on this PC (Hyper-V and
/// WSL's vEthernet, VMware, VirtualBox, Docker): private addresses no phone
/// can reach, so they stay out of the pairing link.
#[cfg_attr(not(windows), allow(dead_code))]
fn virtual_adapter(name: &str, description: &str) -> bool {
    const MARKS: [&str; 7] = [
        "vethernet",
        "hyper-v",
        "wsl",
        "vmware",
        "virtualbox",
        "docker",
        "loopback",
    ];
    let both = format!("{name} {description}").to_lowercase();
    MARKS.iter().any(|m| both.contains(m))
}

#[cfg(test)]
mod tests {
    use super::{sort, virtual_adapter};
    use std::net::Ipv4Addr;

    #[test]
    fn public_networks_are_left_out() {
        let home = "{11111111-AAAA-4000-8000-000000000001}".to_string();
        let cafe = "{22222222-BBBB-4000-8000-000000000002}".to_string();
        let vpn = "{33333333-CCCC-4000-8000-000000000003}".to_string();
        let adapters = vec![
            (cafe.clone(), Ipv4Addr::new(10, 20, 0, 7)),
            (vpn.clone(), Ipv4Addr::new(100, 92, 4, 1)),
            (home.clone(), Ipv4Addr::new(192, 168, 1, 20)),
        ];
        // Windows writes the ID without braces, in any case.
        let private = vec!["11111111-aaaa-4000-8000-000000000001".to_string()];
        let found = sort(adapters.clone(), Some(&private));
        assert_eq!(
            found.addrs,
            vec![
                ("lan", Ipv4Addr::new(192, 168, 1, 20)),
                ("netbird", Ipv4Addr::new(100, 92, 4, 1)),
            ]
        );
        assert_eq!(found.public, 1);
        // Windows couldn't say: only the VPN, never the networks.
        let found = sort(adapters, None);
        assert_eq!(found.addrs, vec![("netbird", Ipv4Addr::new(100, 92, 4, 1))]);
        assert_eq!(found.public, 2);
    }

    #[test]
    fn virtual_machine_adapters_are_left_out() {
        assert!(virtual_adapter(
            "vEthernet (WSL (Hyper-V firewall))",
            "Hyper-V Virtual Ethernet Adapter"
        ));
        assert!(virtual_adapter(
            "VMware Network Adapter VMnet8",
            "VMware Virtual Ethernet Adapter for VMnet8"
        ));
        assert!(virtual_adapter(
            "Ethernet 3",
            "VirtualBox Host-Only Ethernet Adapter"
        ));
        assert!(!virtual_adapter("Wi-Fi", "Intel(R) Wi-Fi 6E AX211 160MHz"));
        assert!(!virtual_adapter("wt0", "WireGuard Tunnel"));
        assert!(!virtual_adapter(
            "Ethernet",
            "Realtek PCIe GbE Family Controller"
        ));
    }
}
