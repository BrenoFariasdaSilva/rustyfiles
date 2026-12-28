# Privacy policy

rustyfiles has no telemetry, no analytics, no crash reporting and no accounts. It does not collect, store or send any information about
you, your files or how you use it.

This program will not transfer any information to other networked systems unless specifically requested by the user or the person
installing or operating it. The connections it can make are listed here, each with what starts it and how to turn it off.

| Connection | When | What is sent | How to turn it off |
|---|---|---|---|
| **Updates** from GitHub (`api.github.com`, `github.com`) | Every two hours, only while Settings › System › Updates › "Check for and download updates automatically" is on (it is by default), and when you press "Check for updates" | An ordinary request for the list of releases, then the download of the new version | Turn that switch off. The Microsoft Store edition asks the Store instead, and the Store installs the update |
| **Add-on and theme catalogue** from GitHub (`raw.githubusercontent.com`, `api.github.com`, `github.com`) | When you open Settings › Add-ons, and when you install or update an add-on or a theme | Ordinary requests for the catalogue files, the add-ons' pictures and their star and download counts, then the download you chose. A picture or a download comes from where its entry in the catalogue says, mostly GitHub | Do not open the Add-ons page |
| **Weather in the Dock** from Open-Meteo (`api.open-meteo.com`, `geocoding-api.open-meteo.com`) | Only when the experimental Dock is on AND you typed a city, or turned on "Use my location" (both off by default); every 30 minutes | The city you typed, or your position rounded to about a kilometre | Leave the city empty and "Use my location" off |
| **Calendars in the Dock** | Only when you entered the address of a published calendar (none by default); at the start and every 30 minutes | An ordinary request to the address you entered | Remove the address |
| **Web search** in HyperSearch | Only when you pick "Search the web" | Your search text, to the search engine you chose, in your browser | Do not pick a web result |
| **Ferry** (files to your other computers) | Only when you turn Ferry on (off by default) | Device discovery and the files you send, on your local network only, directly between your devices | Leave Ferry off |
| **Sharing a speed test result** (`rustyfiles.com`) | Only when you press Share or copy its link | The test's result, so that the short link can show it | Do not share it |
| **Git** (fetch, pull, push) | Only when you press it | What Git itself sends to your repository's server | Do not press it |
| **Links** (GitHub, the website, Discord, donations) | Only when you click them | Your browser opens the page | Do not click them |

An add-on is a separate program, most of them by other people: what it connects to is described in its own repository.

Network folders, FTP servers and phones you open are reached because you opened them, with the credentials you gave Windows or the app.

## Third parties

When one of the connections above is used, that service's own privacy policy applies:
[GitHub](https://docs.github.com/en/site-policy/privacy-policies/github-general-privacy-statement),
[Open-Meteo](https://open-meteo.com/en/terms#privacy), and the search engine you chose in Settings.

## Uninstalling

rustyfiles is removed with Windows Settings › Apps › Installed apps › rustyfiles › Uninstall (or `scoop uninstall rustyfiles` for the
Scoop copy). Your settings stay in `%APPDATA%\rustyfiles` until you delete that folder. Anything rustyfiles changed in
Windows on your request (default file manager, Open / Save dialogs, the Dock) is given back when you turn it off in Settings.

Questions: open an issue at https://github.com/gelenmedya/rustyfiles/issues.
