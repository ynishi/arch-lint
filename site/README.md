# The arch-lint site

This is the source of the project site. It uses Hugo, with the Hextra theme as a Hugo module.

## Where the pages come from

- The home page and Getting started are written here, in `content/`.
- The other pages under Docs are the files in `docs/` at the root of the repository. They are written once, there, and read on GitHub as they are. The content adapter `content/docs/_content.gotmpl` makes a page of each and says what it changes on the way (the title, links between files, links out of `docs/`). A new file in `docs/` gets a page with no change here; add its name to `$order` in the adapter to place it in the sidebar.
- `docs/img/` is served at `img/`, so the home page shows the same picture as the README.

Do not copy text from `docs/` or the README into `content/`. Link to the page instead.

## Tools

The tools the site needs, and their versions, are in `mise.toml` at the root of the repository. `mise install` installs them. Without mise, put Go and the Hugo version that `mise.toml` names on your `PATH`.

## Commands

Run these from the root of the repository.

| Command | What it does |
|---|---|
| `make site-serve` | Serves the site on this machine, with live reload. |
| `make site-build` | Builds the site into `site/public`. The `site` job of the CI workflow runs it. |

`make site-build BASE_URL=<address>` builds for another address. The deploy uses this.

## Publishing

Publishing is a person's decision. The workflow `pages.yml` runs only when someone starts it by hand, and only on `main`.

The repository owner sets this up once:

1. In the repository settings, under Pages, choose GitHub Actions as the source.
2. In the `github-pages` environment, add required reviewers, and limit deployment branches to `main`.

To publish, run the `pages` workflow from the Actions tab.
