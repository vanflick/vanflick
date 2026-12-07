# Settings folder: notes for AI agents

- Never edit or delete a file here. Add entries only with the command, which validates them and writes one new file per entry: `vanflick add bookmark --title "<title>" --url "<https url>"`, or for a subscription `vanflick add channel --url "<channel address or @handle>"`.
- See what is set and where it came from with `vanflick config show --origin`, and the folder with `vanflick config path`.
- `*.local.toml` and `hosts/` hold values for one computer. Never put cookies, passwords or tokens in this folder.
