# Screen Sharing

Watch and use Bramble's desktop from another computer with any VNC viewer. It is off until switched on.

## Turn it on

System Settings → Network → Screen Sharing: set a password, then turn the switch on. From a shell, as root:

    vncpasswd
    vncd enable          # port 5900; vncd enable PORT for another

The password needs at least 8 characters, of which VNC uses the first 8. Without a password the server does not start. If the firewall is on, allow Screen Sharing there; the pane says when the port is blocked.

## Connect

- **Mac:** Finder → Go → Connect to Server, then `vnc://ADDRESS`.
- **PC or Linux:** any VNC viewer, with `ADDRESS:5900`.
- **Through SSH**, from anywhere outside your own network:

      ssh -L 5901:127.0.0.1:5900 USER@ADDRESS

  then point the viewer at `127.0.0.1:5901` (`vnc://127.0.0.1:5901` on a Mac).

A mark shows in the menu bar while somebody is connected. Up to 8 viewers can be connected at once.

## Options

- **View only** (`vncd option view-only on`): viewers see the picture, and their keys, pointer and clipboard are not taken.
- **Only through SSH** (`vncd option ssh-only on`): the server listens on 127.0.0.1 only.
- **Disconnect all** (`vncd disconnect`) drops every viewer.

## What is not encrypted

Nothing that Screen Sharing sends is encrypted: the picture, the keys and the clipboard cross the network as they are. Outside your own network, use it through SSH, with *Only through SSH* on.

## Cost

With no viewer the server sleeps and the kernel writes no frames for it. With a viewer, the kernel only notes what each finished frame is made of; reading, comparing and packing the pixels is the server's work, on its own threads.

`make test-vnc-planes BOARD=pi3 GPU=sim` compares a viewer's picture with the screen and checks the options. See `man vncd` and `man vncpasswd`.
