# ParchBeam Protocol Specification (Draft RFC)

## Status of This Document

This document describes ParchBeam, a peer to peer protocol for transferring PBAR backup archives directly between two machines during a Parch Linux migration or fresh install. It is written in the style of an engineering RFC and is intended as the reference for implementation. It is not yet final and should be revised as implementation experience accumulates.

## Current implementation

Beam supports local discovery, direct addresses, pairing, archive transfer and resume. Sending selected files first creates a private temporary archive. Resume across sender restarts requires an existing archive. The receiver saves the verified backup to the chosen folder and offers to open it in Restore.

The draft below includes future work, including streaming directly from backup creation, relay support and starting restore work before the full archive arrives.

## 1. Abstract

ParchBeam defines a discovery, pairing, and streaming protocol that lets an old machine send a PBAR archive directly to a new Parch Linux installation over a local network, without an intermediate USB device, without uploading the archive to a cloud service, and without exposing plaintext to the network even if the transport layer were somehow compromised. The protocol is built around the existing PBAR chunk boundary and AEAD scheme so that a backup in progress can be streamed as it is produced rather than requiring a completed file on disk before a transfer can begin. Beyond application data and personal files, ParchBeam also carries saved Wi-Fi network profiles from the sender's NetworkManager store, so a freshly installed machine can rejoin the user's home or office network without the user having to remember or retype a single password.

## 2. Motivation

A user reinstalling or replacing a machine currently has three realistic options. They can write a PBAR archive to a USB drive and carry it physically. They can upload it to some cloud storage and download it again, which is slow and requires trusting a third party with an encrypted blob it cannot read but can still lose or delay. Or they can improvise something with `scp` or `rsync`, which requires manually setting up SSH keys or passwords on a machine that may not even be fully configured yet. None of these match the experience Parch wants for a first run migration. ParchBeam exists to close that gap the same way AirDrop closes it for Apple devices and Nearby Share closes it for Android, except built specifically around the PBAR format and open enough that Parch controls the whole stack.

## 3. Terminology

Throughout this document, sender refers to the machine that holds the archive or is currently producing one, and receiver refers to the machine that will write the archive to disk and eventually trigger a restore. Session refers to a single ParchBeam handshake through completion or cancellation. Chunk refers to a single 64KB AEAD unit as already defined by the PBAR container format. SAS refers to the short authentication string shown to the user during pairing.

## 4. Design Goals

The protocol must work with zero prior configuration between two machines that have never seen each other before, on a network neither machine controls, such as a hostel router or a coffee shop access point. It must resist a man in the middle who is present on that same network at the time of pairing. It must survive a dropped Wi-Fi association or a laptop sleeping mid transfer without restarting the whole archive from byte zero. It must not require either machine to have internet access when both machines are on the same LAN. It must allow the receiver to begin useful work, specifically package resolution, before the full archive has arrived. And it must degrade gracefully to a relay when the two machines are not on the same network segment, without ever giving that relay the ability to read the payload.

## 5. Non-Goals

ParchBeam is not a general purpose file transfer tool and does not attempt to replace `rsync`, Syncthing, or a general LAN sharing utility. It is scoped specifically to PBAR archives and the migration workflow around them. It does not attempt to provide account based identity or long term device trust across many sessions, since a migration is typically a one time event between two machines that will not need to repeat the handshake regularly.

## 6. Protocol Layering

The protocol is organized into four layers, each independently replaceable in principle, though the reference implementation ships all four together.

```
+-------------------------------------------------------------------------+
|  Layer 4   PBAR Payload Framing                                          |
|            reuses the existing 64KB AEAD chunk boundary and nonce scheme |
+-------------------------------------------------------------------------+
|  Layer 3   ParchBeam Session Protocol                                    |
|            manifest exchange, chunk sequencing, resume, cancellation     |
+-------------------------------------------------------------------------+
|  Layer 2   Transport Security                                            |
|            QUIC with TLS 1.3 on LAN, ephemeral WireGuard tunnel in relay  |
+-------------------------------------------------------------------------+
|  Layer 1   Discovery                                                     |
|            mDNS/DNS-SD on LAN, rendezvous server for cross network mode  |
+-------------------------------------------------------------------------+
```

The reason for keeping transport security and payload security as two independent layers rather than collapsing them into one is that PBAR chunks are already ciphertext by the time they reach layer 3. Even if the QUIC connection at layer 2 were somehow downgraded or the relay at layer 1 were malicious, the attacker would still only ever see AES-256-GCM ciphertext produced from an Argon2id derived key that never leaves the two endpoints. Layer 2 exists to protect metadata such as filenames, manifest contents, and timing, not to be the only thing standing between an attacker and the user's home directory.

## 7. Discovery Phase

On the local network, the sender advertises a DNS-SD service of type `_parchbeam._udp.local.` carrying its hostname, protocol version, and a discovery token that rotates on a short interval so that a passive observer on the same network segment cannot correlate advertisements across separate sessions or fingerprint the machine over time. The receiver's discovery listener resolves this record and presents the sender's hostname to the user for confirmation before any cryptographic material is exchanged.

```
      SENDER                                            RECEIVER
        |                                                   |
        |----  mDNS advertise _parchbeam._udp.local  ------>|
        |            (rotating token, hostname)              |
        |                                                   |
        |                              [user sees "Beam from OLD-PC?"]
        |                                                   |
        |<---------------  connect request  ----------------|
        |                                                   |
```

When the two machines are not on the same broadcast domain, for instance a laptop on a guest Wi-Fi network and a desktop on the wired LAN behind a different VLAN, mDNS will not traverse the boundary. In that case the sender can display a short connect code on screen, combining a rendezvous identifier with the discovery token, which the user enters manually on the receiver, or scans as a QR code if a phone is used as an intermediary to type the code faster. This path is covered further in the relay section.

## 8. Pairing and Key Exchange

Once a connection request is accepted by the user, both machines generate an ephemeral X25519 key pair for that session only. These keys are never persisted and are discarded when the session ends, whether it completes successfully or is cancelled. The two public keys are exchanged, and both sides independently compute a short authentication string by hashing the concatenation of both public keys together with a session salt, then rendering a portion of that hash as a sequence of digits.

```
      SENDER                                            RECEIVER
        |                                                   |
        |------------  ephemeral pubkey A  ----------------->|
        |<-----------  ephemeral pubkey B  -------------------|
        |                                                   |
   [derive SAS from                                  [derive SAS from
    hash(A || B || salt)]                              hash(A || B || salt)]
        |                                                   |
   [display "42-71-19"]                              [display "42-71-19"]
        |                                                   |
        |         user compares both screens, confirms       |
        |<================================================>|
        |                                                   |
   [derive session key                              [derive session key
    via X25519 + HKDF]                                via X25519 + HKDF]
```

This is the same numeric comparison model used by Bluetooth Secure Simple Pairing and by Signal's safety number confirmation. It is deliberately chosen over a bare accept button because a bare accept button provides no protection against an active attacker on the same network who intercepts the key exchange and substitutes their own keys on both sides. Requiring the user to read a short number off both screens and confirm they match closes that gap without requiring either machine to have a pre-existing trust relationship, an account, or a certificate authority.

If the user declines, or if the two displayed strings do not match, the session is aborted immediately and both ephemeral key pairs are discarded. No manifest or payload data is ever exchanged prior to this confirmation step.

## 9. Session Establishment and Manifest Exchange

Once pairing is confirmed, the sender transmits a manifest offer containing the PBAR manifest JSON exactly as it would appear inside the archive itself, along with the total payload size and a whole archive digest. The receiver inspects this manifest, checks available disk space, and either accepts or rejects with a reason.

```
      SENDER                                            RECEIVER
        |                                                   |
        |----------  MANIFEST_OFFER  ----------------------->|
        |            (manifest JSON, size, digest)            |
        |                                                   |
        |                                        [check disk space,
        |                                         check package list]
        |                                                   |
        |<---------  MANIFEST_ACCEPT  ------------------------|
        |            or MANIFEST_REJECT(reason)               |
```

Because the manifest is small relative to the archive payload, typically a few kilobytes, this exchange happens almost instantly. The receiver can begin resolving the package list from `appsb/apps.txt` and `flatpakb/flatpak_apps.txt` against pacman, paru, and flatpak repositories while the much larger `homeb` payload is still in transit, described further in section 13. The manifest additionally lists a `wifib/networks.json` entry, described in section 13a, whose small size means saved network profiles are available to the receiver essentially as soon as the manifest itself arrives, well before the home directory payload finishes.

## 10. Payload Streaming

The payload is transmitted as a sequence of chunks identical in structure to the chunks already defined inside a PBAR file on disk. Each chunk carries a monotonically increasing sequence number, a nonce derived from the session's base nonce combined with that sequence number, and the AEAD ciphertext and tag for that 64KB segment. The receiver writes each verified chunk to a `.pbar.partial` file and periodically acknowledges the highest contiguous sequence number it has verified.

```
      SENDER                                            RECEIVER
        |                                                   |
        |----------  CHUNK seq=0  --------------------------->|
        |----------  CHUNK seq=1  --------------------------->|
        |----------  CHUNK seq=2  --------------------------->|
        |<---------  CHUNK_ACK up_to=2  -----------------------|
        |----------  CHUNK seq=3  --------------------------->|
        |                    ...                              |
        |----------  PROGRESS bytes_sent, eta  --------------->|
        |                    ...                              |
        |----------  COMPLETE digest  ------------------------>|
        |<---------  VERIFY OK  --------------------------------|
```

Flow control is receiver driven. The sender will not allow more than a small fixed window of unacknowledged chunks to be in flight at once, which bounds memory usage on both ends and gives the receiver a natural mechanism to slow the sender down if disk writes fall behind network throughput, simply by delaying its next `CHUNK_ACK`.

## 11. Resume After Interruption

Because each chunk is independently verifiable through its own AEAD tag, a partially received archive is not corrupt, it is simply incomplete. If the connection drops, whether from Wi-Fi roaming, a laptop lid closing, or a manual pause, the receiver retains its `.pbar.partial` file along with the highest sequence number it has verified. On reconnection, discovery and pairing repeat exactly as described in sections 7 and 8, since ephemeral keys are never reused across sessions, but the manifest offer now carries a resume token matching the digest of the partial file already on the receiver.

```
      SENDER                                            RECEIVER
        |                                                   |
        |     [connection drops mid stream at seq=1400]        |
        |                                                   |
        |          [rediscovery, re-pairing per sections 7-8] |
        |                                                   |
        |----------  MANIFEST_OFFER resume_token  ------------>|
        |<---------  MANIFEST_ACCEPT resume_from=1401  ---------|
        |                                                   |
        |----------  CHUNK seq=1401  -------------------------->|
        |                    ...                              |
```

This means an interrupted transfer of a large home directory resumes in seconds rather than restarting a multi hour transfer from zero.

## 12. Cross Network Relay Mode

When mDNS discovery is not possible because the two machines are not on the same broadcast domain, ParchBeam falls back to a rendezvous mechanism built on the same Netbird and WireGuard mesh infrastructure already used to route Parch's continuous integration ISO builds to the Iran based mirror. The rendezvous server's role is limited strictly to helping the two machines find each other and exchange connection information. It does not see manifest contents, payload chunks, or the ephemeral keys generated in section 8, since those are established directly between the two endpoints once a path is found. When both machines sit behind symmetric NAT and a direct path genuinely cannot be established, traffic is relayed, but the relay only ever forwards already encrypted PBAR chunks and the session layer's own TLS or WireGuard encrypted frames, meaning the relay operator, even if fully malicious, learns nothing beyond the size and timing of the transfer.

## 13. Post Transfer Orchestration

The manifest offer described in section 9 arrives long before the payload finishes, which allows the receiver to begin package restoration while the archive is still streaming rather than after. Once the manifest is accepted, the receiver can launch `pacman` or `paru` against the package list and `flatpak install` against the Flatpak application list in the background. By the time the `homeb`, `gnupgb`, and `sshb` segments of the payload have finished writing and their POSIX permissions have been restored, the package layer is often already complete or close to it, so the two normally sequential phases of a migration, restoring packages and restoring personal files, overlap instead of stacking end to end.

## 13a. Saved Wi-Fi Network Migration

A fresh Parch install typically has no saved networks at all, which means the very first thing a user needs after a migration is often the one thing ParchBeam is best positioned to hand over automatically, since the old machine already has every network it has ever joined sitting in NetworkManager's connection store. PBAR already reads dotfiles and application data out of the home directory, but Wi-Fi profiles on a NetworkManager based system live outside the home directory entirely, under `/etc/NetworkManager/system-connections/`, and are only readable by root. Capturing them requires the backup process on the sender to run its NetworkManager export step with elevated privileges, distinct from the rest of PBAR's normal user level file collection.

The sender's backup step reads each connection profile through `nmcli` rather than copying the raw keyfiles directly, since `nmcli -s connection show <name>` returns the profile including the secrets in a stable, parseable form regardless of whether the underlying storage is a keyfile, a legacy ifcfg file, or a profile stored in the GNOME keyring. Each profile is normalized into a single JSON record inside `wifib/networks.json`, capturing the SSID, the security type, the pre shared key or enterprise credentials where applicable, and the small set of connection preferences worth carrying over such as whether the network is set to autoconnect and its relative autoconnect priority. Enterprise networks using 802.1X are captured as well, including the identity and password fields, though certificate based enterprise networks record only the certificate reference rather than attempting to bundle the certificate file itself, since that file is better left to the existing home directory or system certificate migration path rather than duplicated into the Wi-Fi record.

```
      SENDER                                            RECEIVER
        |                                                   |
        |----------  MANIFEST_OFFER  ----------------------->|
        |            includes wifib/networks.json entry       |
        |                                                   |
        |<---------  MANIFEST_ACCEPT  ------------------------|
        |                                                   |
        |----------  CHUNK seq=0 (wifib segment first)  ----->|
        |<---------  CHUNK_ACK  --------------------------------|
        |                                                   |
        |                                        [nmcli connection import
        |                                         for each profile,
        |                                         happens in parallel with
        |                                         package restoration]
        |                                                   |
        |----------  CHUNK seq=1..N (homeb, gnupgb, sshb)  -->|
```

Ordering the `wifib` segment first inside the payload stream, ahead of the much larger `homeb` segment, is a deliberate scheduling choice rather than an accident of manifest layout, since it means a user who is migrating over a temporary Ethernet cable or a phone hotspot regains their normal home Wi-Fi network within the first few chunks of the transfer rather than waiting for the entire archive to finish. The receiver applies each profile through `nmcli connection import type wifi file <path>` after reconstructing a keyfile formatted connection from the JSON record, then triggers a reconnect attempt only for the network matching the SSID currently reachable, leaving the rest saved but dormant exactly as they would have been on the old machine.

Because saved Wi-Fi credentials are exactly the kind of secret an attacker most wants out of a stolen or intercepted backup, being often reusable to gain access to a home or office network well after the migration itself is long finished, the `wifib/networks.json` segment receives no special exemption from PBAR's existing Argon2id and AES-256-GCM protections, and in fact deserves particular attention in the security review described in section 17. The segment is encrypted as an ordinary PBAR payload segment like any other, but implementers should resist the temptation to ever write it to an unencrypted temporary file during either the export step on the sender or the import step on the receiver, since a plaintext temp file defeats the protection the rest of the protocol goes to considerable effort to provide.

## 14. Wire Format

All session layer messages, meaning everything above the raw PBAR chunk bytes, are encoded as CBOR and framed with a fixed eight byte header before the encoded body.

```
+----------------+----------------+--------------------------+
| u8  msg_type   | u32 len (LE)   | CBOR payload (len bytes)  |
+----------------+----------------+--------------------------+
```

| msg_type | Name             | Direction          | Contents |
|----------|------------------|---------------------|----------|
| 0x01 | HELLO | both | ephemeral X25519 public key, protocol version, hostname |
| 0x02 | SAS_CONFIRM | both | acknowledgement that the displayed short authentication string was confirmed by the user |
| 0x03 | MANIFEST_OFFER | sender to receiver | manifest JSON, total payload size, whole archive digest, optional resume token |
| 0x04 | MANIFEST_ACCEPT | receiver to sender | acceptance, or rejection with a reason string, optional resume_from sequence number |
| 0x05 | CHUNK | sender to receiver | sequence number and the 64KB AEAD ciphertext with tag for that chunk |
| 0x06 | CHUNK_ACK | receiver to sender | highest contiguous verified sequence number |
| 0x07 | PROGRESS | sender to receiver | bytes sent so far, estimated time remaining |
| 0x08 | CANCEL | either | reason string, ends the session gracefully |
| 0x09 | COMPLETE | sender to receiver | final whole archive digest |
| 0x0A | RESTORE_STATUS | receiver to sender | optional live status of package and flatpak restoration, shown back to the sending user for reassurance |

## 15. State Machine

The full session lifecycle, combining both endpoints into a single view, is as follows.

```
                         +-----------+
                         |   IDLE    |
                         +-----------+
                               |
                       discovery / connect
                               v
                         +-----------+
                         | PAIRING   |  <-- SAS displayed, awaiting user confirmation
                         +-----------+
                          /         \
                confirmed /           \ mismatch or declined
                        v               v
                +-------------+   +-----------+
                | MANIFESTING |   | ABORTED   |
                +-------------+   +-----------+
                       |
              accepted / rejected
                    /       \
                   v         \
            +------------+    v
            | STREAMING  |  +-----------+
            +------------+  | ABORTED   |
                  |         +-----------+
        interrupted  \  all chunks acked
                v      v
        +-------------+   +------------+
        | INTERRUPTED |   | VERIFYING  |
        +-------------+   +------------+
                |                |
         reconnect,          digest ok
         resume from     /            \ digest mismatch
         last acked     v              v
              \    +-----------+  +-----------+
               \-->| STREAMING |  | FAILED    |
                   +-----------+  +-----------+
                                        |
                                 (per section 16)
                                        v
                                 +-----------+
                                 | COMPLETE  |
                                 +-----------+
                                        |
                              triggers package and
                              flatpak restoration
                              per section 13
```

## 16. Error Handling

A digest mismatch at the end of a transfer, meaning the whole archive digest computed by the receiver does not match the one sent in the COMPLETE message despite every individual chunk's AEAD tag having verified correctly, is treated as a session integrity failure rather than a silent success. The receiver does not proceed to restoration in this case. Instead it retains the partial file, reports the failure to the user, and offers to restart the streaming phase from the last known good sequence number using the resume mechanism in section 11, since the far more common cause of this situation is a dropped chunk near the very end of the stream rather than deliberate tampering, which would already have been caught chunk by chunk.

A CANCEL message received at any point after pairing tears the session down immediately on both ends, discards ephemeral key material, and leaves the partial file in place with its resume metadata intact, so that a user who cancels because they need to close the laptop lid for ten minutes is not forced to start over.

## 17. Security Considerations

The threat model ParchBeam is designed against includes a passive observer on the same local network who wants to identify that a transfer is happening and fingerprint the participating machines, and an active attacker on the same local network who attempts to intercept the pairing handshake and substitute their own keys on one or both sides. It explicitly does not attempt to defend against an attacker who already has code execution on either endpoint, since at that point the archive's own Argon2id and AES-256-GCM protections are the relevant defense, not the transport protocol moving it.

Passive fingerprinting is mitigated by rotating the mDNS discovery token on each advertisement window, described in section 7. Active interception during pairing is mitigated by the SAS confirmation step described in section 8, which requires the attacker to also defeat a human visually comparing two short numbers on two screens, a much higher bar than silently substituting keys on the wire. Forward secrecy across sessions is provided because ephemeral X25519 keys are generated fresh per session and never written to disk. Confidentiality of the payload itself does not depend on the transport layer at all, since PBAR chunks are already ciphertext before they reach layer 3, meaning even a fully compromised relay in section 12 cannot recover plaintext without also compromising the Argon2id derived key, which never leaves the two endpoints.

The saved Wi-Fi network segment introduced in section 13a deserves a note of its own, since it is arguably the single most sensitive segment in the entire archive, more so than most application data, because a leaked network profile remains useful to an attacker for as long as the corresponding password on the router itself goes unchanged, well past the point where the migration that produced the backup is forgotten. Nothing about that segment is exempted from the AEAD protection the rest of the payload receives, but implementers should treat the export step on the sender and the import step on the receiver as privileged operations, running only as long as needed with root access, and should avoid any intermediate plaintext representation of a connection profile touching disk, since a temporary keyfile written unencrypted during import would quietly undo the protection the rest of this document is built around.

## 18. Implementation Notes

The reference implementation is expected to be written in Rust, reusing the existing `pbar-core` crate for chunk framing and AEAD handling rather than reimplementing it. Discovery uses `mdns-sd`, which is Avahi compatible and avoids a hard dependency on the system Avahi daemon being present. Transport uses `quinn` with `rustls` for the LAN and direct connect paths, and the existing WireGuard tooling already deployed for CI routing for the relay path. Session framing uses `ciborium` for CBOR encoding, chosen over JSON for a binary streaming channel to avoid base64 inflation of chunk payloads. Key exchange uses `x25519-dalek`, and the short authentication string is derived with `sha2`. The GUI follows the same GTK4 and Libadwaita conventions as the rest of the Parch backup application under the `com.parchlinux.backup` application id, so pairing, progress, and restoration status appear as a natural extension of the existing backup and restore screens rather than a separate tool.

## 19. Future Work

Items intentionally deferred from the first implementation include peer discovery over Bluetooth Low Energy as a lower power alternative to mDNS for laptop to laptop transfers where Wi-Fi is not yet configured on the new machine, multi receiver fan out for classroom or lab deployment scenarios where one machine seeds several new installs at once, and a headless command line mode for the relay path suitable for scripted server to server migrations rather than the interactive desktop pairing flow described throughout this document.
