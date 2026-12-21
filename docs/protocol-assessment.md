# Why Frostlight uses SSH

Frostlight needs to launch Mac apps and carry video, audio, input and file
transfers between two machines that can already reach each other. OpenSSH
handles authentication and encryption. The same SSH configuration works
for the launcher, pinned shortcuts and command-line viewer.

[FROST2](transport.md) adds bounded records and
stale-input checks. Reliable ordered delivery still has a cost. A file
upload can delay acknowledgements. [Pacing](pacing.md) gives small control
records time to get through between chunks. Independent SSH commands can
share a TCP connection through a multiplexing master.

## Where to investigate stalls

1. Separate decode time from the rest of the frame acknowledgement delay.
   Compare [hardware and software decoding](decoder.md) on the same content.
2. Check [adaptive video](adaptive.md) under motion. Compare queueing,
   frame sizes, audio starvation and time to visible response at the same
   resolution with and without file transfers.
3. Test actual network loss and jitter once decode fits the frame budget.
   An artificial application stall does not reproduce packet loss.

Consider separate reliable and expiring media paths if packet loss remains
a bottleneck. Any comparison needs equivalent endpoint authentication,
recovery, image quality and audio playback. A short local echo test alone
cannot establish the benefit of changing transports.
