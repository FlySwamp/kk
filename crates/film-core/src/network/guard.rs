//! The only way out of the torrent engine. A tracker says who shares, and one that lies must not make
//! us knock at the doors of the home network.
//!
//! The engine takes a list of addresses to refuse, but forgets it while it asks people what a
//! torrent holds. A proxy is what it never goes around: this one speaks SOCKS5 (RFC 1928), to this
//! computer only.

use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader, copy, copy_buf};
use tokio::net::{TcpListener, TcpStream, lookup_host};
use tokio::time::sleep;

use crate::network::client::is_public;

const BUFFER: usize = 64 * 1024;
const VERSION: u8 = 5;
const DONE: u8 = 0;
const REFUSED: u8 = 2;

/// Lets out to public addresses, and to the `known` ones.
pub(crate) async fn stand(door: TcpListener, known: Vec<SocketAddr>) {
    let known: Arc<[SocketAddr]> = known.into();
    loop {
        match door.accept().await {
            Ok((asker, _)) => {
                tokio::spawn(let_out(asker, known.clone()));
            }
            // Too many connections: some will end.
            Err(_) => sleep(Duration::from_millis(100)).await,
        }
    }
}

async fn let_out(mut asker: TcpStream, known: Arc<[SocketAddr]>) -> io::Result<()> {
    asker.set_nodelay(true)?;
    let [version, ways] = asker.read_u16().await?.to_be_bytes();
    if version != VERSION {
        return Err(io::ErrorKind::InvalidData.into());
    }
    asker.read_exact(&mut vec![0; ways.into()]).await?;
    asker.write_all(&[VERSION, DONE]).await?;

    let [_, _, _, kind] = asker.read_u32().await?.to_be_bytes();
    let host = match kind {
        1 => IpAddr::from(asker.read_u32().await?.to_be_bytes()).to_string(),
        4 => IpAddr::from(asker.read_u128().await?.to_be_bytes()).to_string(),
        // The name of a tracker, which may lead to the home network too.
        _ => {
            let mut name = vec![0; asker.read_u8().await?.into()];
            asker.read_exact(&mut name).await?;
            String::from_utf8_lossy(&name).into_owned()
        }
    };
    let port = asker.read_u16().await?;
    let person = match lookup_host((host, port)).await {
        Ok(found) => {
            let allowed = found.filter(|a| is_public(a.ip()) || known.contains(a));
            TcpStream::connect(&*allowed.collect::<Vec<_>>()).await
        }
        Err(error) => Err(error),
    };
    let answer = if person.is_ok() { DONE } else { REFUSED };
    // Then the address we go out from, which nobody reads.
    let answer = [VERSION, answer, 0, 1, 0, 0, 0, 0, 0, 0];
    asker.write_all(&answer).await?;

    let mut person = person?;
    person.set_nodelay(true)?;
    let (mut from_us, mut to_us) = asker.split();
    let (from_them, mut to_them) = person.split();
    let mut from_them = BufReader::with_capacity(BUFFER, from_them);
    // Once one side leaves, the other has nobody to talk to.
    tokio::select! {
        done = copy(&mut from_us, &mut to_them) => done,
        done = copy_buf(&mut from_them, &mut to_us) => done,
    }?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_name_that_leads_home_is_refused_unless_known() {
        let home = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = home.local_addr().unwrap();
        for (known, expected) in [(vec![], REFUSED), (vec![address], DONE)] {
            let door = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut asker = TcpStream::connect(door.local_addr().unwrap())
                .await
                .unwrap();
            let guard = tokio::spawn(stand(door, known));
            let mut request = vec![VERSION, 1, 0, VERSION, 1, 0, 3, 9];
            request.extend(b"localhost");
            request.extend(address.port().to_be_bytes());
            asker.write_all(&request).await.unwrap();
            let mut answer = [0; 12];
            asker.read_exact(&mut answer).await.unwrap();
            assert_eq!(answer[..4], [VERSION, DONE, VERSION, expected]);
            guard.abort();
        }
        let (mut visitor, _) = home.accept().await.unwrap();
        assert_eq!(visitor.read(&mut [0; 8]).await.unwrap(), 0, "only one came");
    }
}
