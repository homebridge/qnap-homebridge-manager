/* Homebridge UI - updates of this app itself: the tag in the header when a
 * newer version is out, the dialog that offers it with its notes, the
 * progress of an update across the app's restart, and the "About this app"
 * part of Preferences. The Homebridge containers are not part of it. */
(function () {
	'use strict';

	const { h, s, icon, t } = HB;

	const STALE_MS = 6 * 3600 * 1000;
	const RELOAD_S = 4;
	const SEEN = 'hb-app-seen'; // the finished update this browser has told about
	const ANNOUNCED = 'hb-app-announced'; // the newest version this browser has announced

	const app = {
		info: null, // GET /app
		checking: false,
		checkError: null,
		job: null, // id of the update being followed
		unwatch: null,
		entry: null, // its last poll (HB.jobs entry)
		dialog: null, // the open progress dialog: { ctl, render }
		about: null, // the About section in an open Preferences dialog: { el, render }
	};
	const tag = document.getElementById('appUpdate');
	const foot = document.getElementById('appFoot');

	function remembered(key) {
		try {
			return window.localStorage.getItem(key);
		} catch (e) {
			return null;
		}
	}

	function remember(key, value) {
		try {
			window.localStorage.setItem(key, value);
		} catch (e) {
			/* only this browser forgets */
		}
	}

	function offered() {
		const i = app.info;
		return i && i.available && i.latest ? i.latest : null;
	}

	function setInfo(info) {
		app.info = info;
		paint();
	}

	function paint() {
		paintTag();
		if (app.about) {
			app.about.render();
		}
	}

	// ---------- the job ----------

	function stepOf(job, key) {
		const st = job && (job.steps || []).find((x) => x.key === key);
		return st ? st.status : null;
	}

	/* The installer has taken over and the app does not answer yet. */
	function restarting(e) {
		return !!(e && e.error && (!e.job || e.job.status === 'running') && stepOf(e.job, 'install') === 'running');
	}

	/* While the package is replaced, the page's own polling would only report errors. */
	function installing() {
		return !!(app.job && app.entry && app.entry.job && app.entry.job.status === 'running' && stepOf(app.entry.job, 'install') === 'running');
	}

	/* The version an update installs: the job names it from the start. */
	function versionOf(job) {
		return (job && job.result && (job.result.version || job.result.to)) || (offered() || {}).version || '';
	}

	/* Follows the update that runs now: the header tag, and how it ended when nobody watches its dialog. */
	function follow(id) {
		if (app.job === id) {
			return;
		}
		if (app.unwatch) {
			app.unwatch();
		}
		app.job = id;
		app.entry = HB.jobs.entry(id);
		app.unwatch = HB.jobs.watch(id, (e) => {
			app.entry = e;
			if (e.finished && app.job === id) {
				finished(e.job);
			}
			paintTag();
		});
		paintTag();
	}

	async function finished(job) {
		if (app.unwatch) {
			app.unwatch();
		}
		app.unwatch = null;
		app.job = null;
		paintTag();
		try {
			setInfo(await HB.api.get('/app'));
		} catch (err) {
			/* the next page load reads it */
		}
		const version = versionOf(job);
		if (job.status === 'succeeded') {
			if (!app.dialog) {
				HB.toast(t('Version {version} is installed. Reload the page to use it.', { version }), 'ok', { timeout: 600000, action: { label: t('Reload'), onClick: () => window.location.reload() } });
			}
		} else {
			remember(SEEN, job.id);
			if (!app.dialog) {
				HB.toast(t('The app was not updated'), 'error', { timeout: 12000, action: { label: t('Show'), onClick: () => openProgress(job.id) } });
			}
		}
	}

	// ---------- the page footer: the app's name and version ----------

	function paintFoot() {
		if (!foot) {
			return;
		}
		const version = (app.info && app.info.version) || (HB.session && HB.session.version);
		if (!version) {
			foot.hidden = true;
			return;
		}
		HB.clear(foot);
		foot.hidden = false;
		HB.append(foot, [
			h('span', { class: 'app-foot-name', text: 'QNAP Homebridge Manager' }),
			h('span', { class: 'app-foot-sep', 'aria-hidden': 'true', text: '·' }),
			h('span', { class: 'app-foot-version', text: t('Version {version}', { version }) }),
		]);
		const next = offered();
		if (next && !app.job) {
			const more = h('button', { type: 'button', class: 'app-foot-new' }, [icon('sparkle', { size: 13 }), h('span', { text: t('Version {version} is available', { version: next.version }) })]);
			more.addEventListener('click', openOffer);
			HB.append(foot, [h('span', { class: 'app-foot-sep', 'aria-hidden': 'true', text: '·' }), more]);
		}
	}

	// ---------- the header tag ----------

	function paintTag() {
		paintFoot();
		if (!tag) {
			return;
		}
		HB.clear(tag);
		tag.className = 'app-tag';
		tag.removeAttribute('title');
		if (app.job) {
			const label = restarting(app.entry) ? t('The app is restarting…') : t('Updating the app…');
			tag.hidden = false;
			tag.classList.add('is-running');
			tag.setAttribute('aria-label', label);
			HB.append(tag, [h('span', { class: 'spinner', 'aria-hidden': 'true' }), h('span', { class: 'app-tag-text', text: label })]);
			return;
		}
		const next = offered();
		if (!next || app.info.skipped) {
			tag.hidden = true;
			return;
		}
		const label = t('Version {version} is available', { version: next.version });
		tag.hidden = false;
		tag.title = t('A new version of this app is out. Click to see what is new.');
		tag.setAttribute('aria-label', label);
		HB.append(tag, [
			h('span', { class: 'app-tag-spark', 'aria-hidden': 'true' }, icon('sparkle', { size: 14 })),
			h('span', { class: 'app-tag-text', text: label }),
			h('span', { class: 'app-tag-short', text: next.version }),
		]);
	}

	if (tag) {
		tag.addEventListener('click', () => {
			if (app.job) {
				openProgress(app.job);
			} else {
				openOffer();
			}
		});
	}

	// ---------- checking ----------

	async function check(manual) {
		if (app.checking) {
			return;
		}
		app.checking = true;
		app.checkError = null;
		paint();
		try {
			setInfo(await HB.api.post('/app/check'));
		} catch (err) {
			if (!err.handled) {
				app.checkError = err;
			}
		}
		app.checking = false;
		paint();
		announce(manual);
	}

	/* A version this browser has not heard of yet gets one toast; the tag stays. */
	function announce(manual) {
		const next = offered();
		if (!next || app.info.skipped || app.job || (!manual && remembered(ANNOUNCED) === next.version)) {
			return;
		}
		remember(ANNOUNCED, next.version);
		HB.toast(t('Version {version} of this app is out', { version: next.version }), 'info', { timeout: 9000, action: { label: t('See what’s new'), onClick: openOffer } });
	}

	/* Tells, once, how the last update went: after the page reloaded into the new version, or after a failure nobody saw. */
	function greet() {
		const l = app.info && app.info.last;
		if (!l || !l.job_id || remembered(SEEN) === l.job_id) {
			return;
		}
		remember(SEEN, l.job_id);
		const at = HB.parseTime(l.at);
		if (at === null || Date.now() - at > 7 * 86400 * 1000) {
			return;
		}
		if (l.ok) {
			const notes = app.info.current;
			HB.toast(t('This app is now version {version}', { version: l.to }), 'ok', {
				timeout: 9000,
				action: notes ? { label: t('See what’s new'), onClick: () => openNotes(notes) } : null,
			});
		} else {
			HB.toast(t('The update to version {version} did not finish. Version {current} is still installed.', { version: l.to, current: app.info.version }), 'error', {
				timeout: 12000, action: { label: t('Show'), onClick: () => openProgress(l.job_id) },
			});
		}
	}

	async function init() {
		paintFoot();
		try {
			setInfo(await HB.api.get('/app'));
		} catch (err) {
			return;
		}
		const i = app.info;
		if (i.job_id) {
			// The page was opened (or reloaded) while the app updates: show where it is.
			follow(i.job_id);
			openProgress(i.job_id);
			return;
		}
		greet();
		const last = HB.parseTime(i.checked_at);
		// After an update, the notes of the version that now runs come with the next check.
		const afterUpdate = i.last && i.last.ok && i.last.to === i.version && !i.current && (last === null || last < HB.parseTime(i.last.at));
		if (last === null || Date.now() - last > STALE_MS || afterUpdate) {
			check(false);
		} else {
			announce(false);
		}
	}

	// ---------- release notes: a little Markdown, built as DOM ----------

	/* **bold**, `code` and [text](https://…) inside a line. */
	function inline(text) {
		const out = [];
		const re = /\*\*([^*]+)\*\*|`([^`]+)`|\[([^\]]+)\]\((https:\/\/[^\s)]+)\)/g;
		let last = 0;
		let m;
		while ((m = re.exec(text))) {
			if (m.index > last) {
				out.push(text.slice(last, m.index));
			}
			if (m[1] !== undefined) {
				out.push(h('strong', { text: m[1] }));
			} else if (m[2] !== undefined) {
				out.push(h('code', { text: m[2] }));
			} else {
				out.push(h('a', { href: m[4], target: '_blank', rel: 'noopener', text: m[3] }));
			}
			last = re.lastIndex;
		}
		if (last < text.length) {
			out.push(text.slice(last));
		}
		return out;
	}

	function renderMarkdown(text) {
		const root = h('div', { class: 'notes' });
		let list = null;
		let para = null;
		let fence = null;
		const flush = () => {
			list = null;
			para = null;
		};
		for (const raw of text.replace(/\r\n?/g, '\n').split('\n')) {
			const line = raw.replace(/\s+$/, '');
			if (fence) {
				if (/^```/.test(line)) {
					fence = null;
				} else {
					fence.textContent += (fence.textContent ? '\n' : '') + line;
				}
				continue;
			}
			let m;
			if (/^```/.test(line)) {
				flush();
				fence = h('code');
				root.appendChild(h('pre', { class: 'notes-code' }, fence));
			} else if (!line.trim()) {
				flush();
			} else if ((m = line.match(/^(#{1,6})\s+(.*)$/))) {
				flush();
				root.appendChild(h(m[1].length <= 2 ? 'h4' : 'h5', null, inline(m[2])));
			} else if (/^(-{3,}|\*{3,})$/.test(line.trim())) {
				flush();
				root.appendChild(h('hr'));
			} else if ((m = line.match(/^\s*(?:[-*+]|\d+[.)])\s+(.*)$/))) {
				para = null;
				const ordered = /^\s*\d/.test(line);
				if (!list || (list.tagName === 'OL') !== ordered) {
					list = h(ordered ? 'ol' : 'ul');
					root.appendChild(list);
				}
				list.appendChild(h('li', null, inline(m[1])));
			} else if (list && /^\s{2,}/.test(raw)) {
				HB.append(list.lastChild, [' ', ...inline(line.trim())]);
			} else {
				list = null;
				if (!para) {
					para = h('p');
					root.appendChild(para);
				} else {
					para.appendChild(document.createTextNode(' '));
				}
				HB.append(para, inline(line.trim()));
			}
		}
		return root;
	}

	/* The part of the notes in the page's language ("### 日本語" after a rule), else all of them. */
	function notesFor(text) {
		const name = HB.i18n.names[HB.i18n.lang()];
		const lines = (text || '').replace(/\r\n?/g, '\n').split('\n');
		const start = lines.findIndex((l) => /^#{1,3}\s+/.test(l) && l.replace(/^#+\s+/, '').trim() === name);
		if (start < 0) {
			return { text: text || '', whole: true };
		}
		let end = lines.length;
		for (let i = start + 1; i < lines.length; i++) {
			if (/^(-{3,}|\*{3,})\s*$/.test(lines[i]) || (/^#{1,3}\s+/.test(lines[i]) && Object.values(HB.i18n.names).includes(lines[i].replace(/^#+\s+/, '').trim()))) {
				end = i;
				break;
			}
		}
		return { text: lines.slice(start + 1, end).join('\n'), whole: false };
	}

	function notesBlock(release) {
		const part = notesFor(release.notes);
		const box = h('div', { class: 'notes-box', tabindex: '0', 'aria-label': t('What’s new') });
		const show = (text) => {
			HB.clear(box);
			box.appendChild(text.trim() ? renderMarkdown(text) : h('p', { class: 'muted', text: t('This version has no notes.') }));
		};
		show(part.text);
		const links = h('div', { class: 'notes-links' });
		if (!part.whole) {
			const all = HB.button(t('Show the full notes'), { size: 'sm', kind: 'ghost', onClick: () => {
				show(release.notes);
				all.remove();
			} });
			links.appendChild(all);
		}
		if (release.url) {
			links.appendChild(HB.button(t('Read on GitHub'), { size: 'sm', kind: 'ghost', icon: 'open', href: release.url }));
		}
		return h('section', { class: 'notes-section' }, [h('h3', { class: 'section-title', text: t('What’s new') }), box, links]);
	}

	function openNotes(release) {
		HB.dialog({
			title: t('What’s new in version {version}', { version: release.version }),
			size: 'md',
			className: 'dlg-appnotes',
			body: [releaseMeta(release), notesBlock(release)],
			actions: ['spacer', { label: t('Close'), kind: 'primary' }],
		});
	}

	function releaseMeta(release) {
		return h('p', { class: 'release-meta' }, [
			release.published_at ? h('span', { text: t('Released {date}', { date: HB.date(release.published_at) }) }) : null,
			release.asset && release.asset.size ? h('span', { text: HB.bytes(release.asset.size) }) : null,
		]);
	}

	// ---------- the offer ----------

	function mark(extra) {
		return h('div', { class: ['app-mark', extra] }, [
			h('img', { src: 'img/mark.svg', alt: '', width: '64', height: '64' }),
			h('span', { class: 'app-mark-spark', 'aria-hidden': 'true' }, icon('sparkle', { size: 16 })),
		]);
	}

	function openOffer() {
		const i = app.info;
		const next = offered();
		if (!next) {
			openSettingsAbout();
			return;
		}
		const versions = h('div', { class: 'versions' }, [
			h('div', { class: 'ver ver-from' }, [h('span', { class: 'ver-label', text: t('Now') }), h('span', { class: 'ver-num', text: t('Version {version}', { version: i.version }) })]),
			h('div', { class: 'ver-arrow', 'aria-hidden': 'true' }, icon('chevronDown')),
			h('div', { class: 'ver ver-to' }, [
				h('span', { class: 'ver-label', text: t('After the update') }),
				h('span', { class: 'ver-num', text: t('Version {version}', { version: next.version }) }),
				next.published_at ? h('span', { class: 'ver-sub', text: t('Released {date}', { date: HB.date(next.published_at) }) }) : null,
			]),
		]);
		const body = [
			h('div', { class: 'upgrade-top app-top' }, [mark(), versions]),
			HB.callout('ok', t('Your Homebridge keep running'), h('p', { text: t('Only this app is replaced, in about a minute. The Homebridge containers are not stopped, and their work folders and HomeKit pairing are not touched.') }), 'shield'),
			notesBlock(next),
			h('p', { class: 'fine-print' }, [icon('shield', { size: 14 }), h('span', { text: t('Downloaded from {repo} on GitHub and installed only if its SHA-256 matches the one GitHub lists for the release.', { repo: i.repo }) })]),
		];
		const actions = [];
		if (!i.skipped) {
			actions.push({ label: t('Skip this version'), kind: 'quiet', onClick: async (c) => {
				c.setBusy(true);
				try {
					setInfo(await HB.api.post('/app/skip', { version: next.version }));
					HB.toast(t('Version {version} is skipped. You can still install it from Preferences.', { version: next.version }), 'info');
					return true;
				} catch (err) {
					HB.fail(err);
					c.setBusy(false);
					return false;
				}
			} });
		}
		actions.push('spacer', { label: t('Later') }, {
			label: t('Update now'), kind: 'primary', icon: 'download', onClick: async (c) => {
				c.setBusy(true);
				const ok = await install(next.version);
				c.setBusy(false);
				return ok;
			},
		});
		HB.dialog({ title: t('Update the app'), size: 'md', className: 'dlg-appupdate', body, actions, focusBody: false });
	}

	async function install(version) {
		try {
			const r = await HB.api.post('/app/install', { version });
			// The dialog that offered it closes first, so the progress takes its place.
			setTimeout(() => {
				follow(r.job_id);
				openProgress(r.job_id);
			}, 0);
			return true;
		} catch (err) {
			const other = err.code === 'busy' && err.details && err.details.job_id;
			if (!other) {
				HB.fail(err);
				return false;
			}
			// Busy: an update another page started, or a task that has to finish first.
			let job = null;
			try {
				job = await HB.api.get('/jobs/' + HB.enc(other));
			} catch (e) {
				/* say why at least */
			}
			if (job && job.kind === 'app_update') {
				setTimeout(() => {
					if (job.status === 'running') {
						follow(other);
					}
					openProgress(other);
				}, 0);
				return true;
			}
			HB.toast(HB.errorText(err), 'warn', {
				timeout: 9000,
				action: job ? { label: t('Show progress'), onClick: () => HB.jobs.openDialog(other, { instance: job.instance, title: HB.jobTitle(job.kind, job.instance || '') }) } : null,
			});
			return false;
		}
	}

	// ---------- the progress ----------

	const R = 52;
	const CIRC = 2 * Math.PI * R;

	function ring() {
		const fill = s('circle', { class: 'ring-fill', cx: '60', cy: '60', r: String(R), 'stroke-dasharray': CIRC.toFixed(2), 'stroke-dashoffset': CIRC.toFixed(2) });
		const svg = s('svg', { class: 'ring-svg', viewBox: '0 0 120 120', 'aria-hidden': 'true' }, [
			s('circle', { class: 'ring-track', cx: '60', cy: '60', r: String(R) }),
			fill,
		]);
		const center = h('div', { class: 'ring-center' });
		const el = h('div', { class: 'ring', role: 'progressbar', 'aria-valuemin': '0', 'aria-valuemax': '100' }, [svg, center]);
		return {
			el,
			set(state, percent, content) {
				el.className = 'ring is-' + state;
				if (typeof percent === 'number') {
					fill.setAttribute('stroke-dashoffset', (CIRC * (1 - percent / 100)).toFixed(2));
					el.setAttribute('aria-valuenow', String(Math.round(percent)));
				} else {
					el.removeAttribute('aria-valuenow');
				}
				HB.clear(center);
				HB.append(center, content);
			},
		};
	}

	/* Download is most of the wait; installing is shown as a spinning arc. */
	function overall(job) {
		const p = job.progress && typeof job.progress.percent === 'number' ? job.progress.percent : 0;
		switch (job.status === 'running' ? (job.steps || []).find((x) => x.status === 'running')?.key : null) {
		case 'download': return 2 + p * 0.78;
		case 'verify': return 84;
		case 'install': return 92;
		default: return job.status === 'succeeded' ? 100 : 2;
		}
	}

	const STEP_WORD = { done: HB.N_('done'), failed: HB.N_('failed'), skipped: HB.N_('skipped'), running: HB.N_('in progress'), pending: HB.N_('waiting') };

	function openProgress(id) {
		if (app.dialog) {
			if (app.dialog.id === id) {
				return;
			}
			app.dialog.ctl.close();
		}
		const r = ring();
		const phase = h('p', { class: 'app-phase', 'aria-live': 'polite' });
		const sub = h('p', { class: 'app-sub' });
		const steps = h('ol', { class: 'steps app-steps', 'aria-label': t('Progress') });
		const outcome = h('div', { class: 'app-outcome', hidden: true });
		const logPre = h('pre', { class: 'log', tabindex: '0', 'aria-label': t('Job log'), 'data-empty': t('Nothing logged yet.') });
		const copyBtn = HB.button(t('Copy'), { icon: 'copy', size: 'sm', onClick: async () => {
			const ok = await HB.copyText(logPre.textContent);
			HB.toast(ok ? t('Log copied') : t('Could not copy. Select the text and copy it yourself.'), ok ? 'ok' : 'warn');
		} });
		const logBox = h('details', { class: 'job-log' }, [h('summary', null, [icon('logs'), h('span', { text: t('Show log') })]), h('div', { class: 'log-tools' }, copyBtn), logPre]);
		let reloadTimer = null;
		let countdown = RELOAD_S;
		let done = false;
		let logShown = -1;
		let stop = null;
		let last = null;

		const ctl = HB.dialog({
			title: t('Update the app'),
			size: 'md',
			className: 'dlg-appprogress',
			body: [h('div', { class: 'app-progress' }, [r.el, h('div', { class: 'app-progress-text' }, [phase, sub, steps])]), outcome, logBox],
			onClose: () => {
				clearInterval(reloadTimer);
				if (stop) {
					stop();
				}
				app.dialog = null;
			},
			actions: ['spacer', { label: t('Continue in the background') }],
			focusBody: false,
		});

		function renderSteps(job) {
			HB.clear(steps);
			for (const st of job.steps || []) {
				steps.appendChild(h('li', { class: ['step', 'is-' + st.status] }, [
					h('span', { class: 'step-mark' }, st.status === 'running' ? h('span', { class: 'spinner' }) : (st.status === 'done' ? icon('check', { size: 14 }) : (st.status === 'failed' ? icon('x', { size: 14 }) : null))),
					h('span', { class: 'step-label', text: HB.msg(st.label) }),
					h('span', { class: 'visually-hidden', text: t('({state})', { state: t(STEP_WORD[st.status] || HB.N_('waiting')) }) }),
				]));
			}
		}

		function renderLog(e) {
			if (e.log.length === logShown) {
				return;
			}
			logShown = e.log.length;
			const frag = document.createDocumentFragment();
			for (const line of HB.logLines(e.log, e.job ? e.job.started_at : null)) {
				const row = h('span', { class: line.raw ? 'l-raw' : null });
				if (line.time !== null) {
					row.appendChild(h('span', { class: 'l-time', text: HB.clockTime(line.time) + '  ' }));
				}
				row.appendChild(document.createTextNode(line.text + '\n'));
				frag.appendChild(row);
			}
			HB.clear(logPre);
			logPre.appendChild(frag);
			logPre.scrollTop = logPre.scrollHeight;
		}

		function succeeded(job) {
			const version = (job.result && job.result.version) || versionOf(job);
			r.set('done', 100, icon('check', { size: 40 }));
			phase.textContent = t('Version {version} is installed', { version });
			const paintCount = () => {
				sub.textContent = t('The page reloads in {seconds} s to start the new version.', { seconds: countdown });
			};
			paintCount();
			ctl.el.classList.add('is-celebrating');
			ctl.setActions(['spacer', { label: t('Stay on this page'), onClick: () => {
				clearInterval(reloadTimer);
				sub.textContent = t('Reload the page to start the new version.');
				ctl.setActions(['spacer', { label: t('Close') }, { label: t('Reload now'), kind: 'primary', icon: 'refresh', onClick: () => window.location.reload() }]);
				return false;
			} }, { label: t('Reload now'), kind: 'primary', icon: 'refresh', autofocus: true, onClick: () => window.location.reload() }]);
			reloadTimer = setInterval(() => {
				countdown -= 1;
				if (countdown <= 0) {
					clearInterval(reloadTimer);
					window.location.reload();
					return;
				}
				paintCount();
			}, 1000);
		}

		function failed(job) {
			const reason = job.error ? HB.msg(job.error.msg || job.error.message) : '';
			r.set('failed', 100, icon('x', { size: 40 }));
			phase.textContent = t('The app was not updated');
			sub.textContent = t('Version {version} is still installed, and the Homebridge containers were not affected.', { version: (app.info && app.info.version) || '' });
			HB.clear(outcome);
			outcome.hidden = false;
			if (reason) {
				outcome.appendChild(HB.callout('error', null, h('p', null, HB.tn('Reason: {reason}', { reason: h('span', { text: reason }) }))));
			}
			logBox.open = true;
			const acts = ['spacer', { label: t('Close') }];
			const next = offered();
			if (next) {
				acts.push({ label: t('Try again'), kind: 'primary', icon: 'refresh', onClick: async (c) => {
					c.setBusy(true);
					const ok = await install(next.version);
					c.setBusy(false);
					return ok;
				} });
			}
			ctl.setActions(acts);
		}

		function render(e) {
			const job = e.job;
			if (!job) {
				r.set('waiting', null, h('span', { class: 'spinner' }));
				phase.textContent = e.error ? t('Waiting for the app to answer…') : t('Starting…');
				return;
			}
			renderSteps(job);
			renderLog(e);
			if (job.status !== 'running') {
				if (!done) {
					done = true;
					if (job.status === 'succeeded') {
						succeeded(job);
					} else {
						failed(job);
					}
				}
				return;
			}
			const version = versionOf(job);
			const pct = overall(job);
			const step = (job.steps || []).find((x) => x.status === 'running');
			const key = step ? step.key : null;
			if (restarting(e)) {
				r.set('spinning', pct, icon('restart', { size: 34 }));
				phase.textContent = t('The app is restarting…');
				sub.textContent = t('Waiting for it to answer again; this page reconnects by itself. It usually takes less than a minute.');
			} else if (key === 'install') {
				r.set('spinning', pct, icon('download', { size: 34 }));
				phase.textContent = t('Installing version {version}…', { version });
				sub.textContent = t('The app restarts, and this page reconnects by itself. Your Homebridge keep running.');
			} else if (key === 'verify') {
				r.set('running', pct, icon('shield', { size: 34 }));
				phase.textContent = t('Checking the download…');
				sub.textContent = t('Its SHA-256 must match the one GitHub lists for the release.');
			} else {
				const p = job.progress && typeof job.progress.percent === 'number' ? job.progress.percent : null;
				r.set('running', pct, p === null ? h('span', { class: 'spinner' }) : h('span', { class: 'ring-pct', text: HB.number(p / 100, { style: 'percent' }) }));
				phase.textContent = t('Downloading version {version}…', { version });
				sub.textContent = t('Your Homebridge keep running while the app updates.');
			}
		}

		app.dialog = { id, ctl, rerender: () => last && render(last) };
		const known = HB.jobs.entry(id);
		render(known || { job: null, error: null, log: '' });
		// One poller per job: this listener only paints; follow() keeps the header and the end of the update.
		stop = HB.jobs.watch(id, (e) => {
			last = e;
			render(e);
		});
		return ctl;
	}

	// ---------- About, in Preferences ----------

	let openSettingsAbout = () => {};

	/* The section Preferences shows; it repaints itself while the dialog is open. */
	function aboutSection() {
		const el = h('section', { class: 'about', 'aria-labelledby': 'aboutTitle' });
		function render() {
			const i = app.info;
			HB.clear(el);
			const version = i ? i.version : (HB.session && HB.session.version) || '—';
			const next = offered();
			let state;
			if (app.job) {
				state = h('p', { class: 'about-state is-running' }, [h('span', { class: 'spinner', 'aria-hidden': 'true' }), h('span', { text: t('Updating the app…') })]);
			} else if (app.checking) {
				state = h('p', { class: 'about-state' }, [h('span', { class: 'spinner', 'aria-hidden': 'true' }), h('span', { text: t('Checking for a new version…') })]);
			} else if (next) {
				state = h('p', { class: 'about-state is-new' }, [icon('sparkle', { size: 16 }), h('span', { text: i.skipped ? t('Version {version} is available (skipped)', { version: next.version }) : t('Version {version} is available', { version: next.version }) })]);
			} else if (app.checkError || (i && i.error_msg)) {
				const reason = app.checkError ? HB.errorText(app.checkError) : HB.msg(i.error_msg);
				state = h('p', { class: 'about-state is-error' }, [icon('alert', { size: 16 }), h('span', { text: t('Could not check for a new version: {reason}', { reason }) })]);
			} else if (i && i.checked_at) {
				state = h('p', { class: 'about-state is-ok' }, [icon('check', { size: 16 }), h('span', { text: t('This is the latest version') })]);
			} else {
				state = h('p', { class: 'about-state' }, [h('span', { text: t('Not checked for a new version yet') })]);
			}
			const buttons = h('div', { class: 'about-actions' });
			if (app.job) {
				buttons.appendChild(HB.button(t('Show progress'), { size: 'sm', kind: 'primary', onClick: () => openProgress(app.job) }));
			} else if (next) {
				buttons.appendChild(HB.button(t('Update…'), { size: 'sm', kind: 'primary', icon: 'download', onClick: openOffer }));
			}
			const checkBtn = HB.button(t('Check now'), { size: 'sm', icon: 'refresh', disabled: app.checking || !!app.job, onClick: () => check(true) });
			buttons.appendChild(checkBtn);
			const links = h('div', { class: 'about-links' }, [
				i && i.current ? HB.button(t('What’s new in this version'), { size: 'sm', kind: 'ghost', onClick: () => openNotes(i.current) }) : null,
				HB.button(t('All versions on GitHub'), { size: 'sm', kind: 'ghost', icon: 'open', href: (i && i.releases_url) || 'https://github.com/homebridge/qnap-homebridge-manager/releases' }),
			]);
			HB.append(el, [
				h('div', { class: 'about-card' }, [
					h('img', { class: 'about-mark', src: 'img/mark.svg', alt: '', width: '44', height: '44' }),
					h('div', { class: 'about-text' }, [
						h('h3', { id: 'aboutTitle', class: 'about-title' }, [h('span', { text: 'QNAP Homebridge Manager' }), h('span', { class: 'about-version', text: t('Version {version}', { version }) })]),
						state,
						i && i.checked_at ? h('p', { class: 'about-checked', title: HB.dateTime(i.checked_at), text: t('Last checked {ago}', { ago: HB.ago(i.checked_at) }) }) : null,
						buttons,
						links,
					]),
				]),
			]);
		}
		render();
		app.about = { el, render };
		return { el, render, detach: () => { if (app.about && app.about.el === el) { app.about = null; } } };
	}

	HB.appUpdate = {
		init,
		check,
		installing,
		openOffer,
		openProgress,
		aboutSection,
		owns: (id) => !!id && id === app.job,
		relang: () => {
			paint();
			if (app.dialog) {
				app.dialog.rerender();
			}
		},
		setSettingsOpener: (fn) => {
			openSettingsAbout = fn;
		},
	};
})();
