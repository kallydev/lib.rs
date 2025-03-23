STYLES=style/public/index.css style/public/search.css
CACHE_FILES=data/crate_data.db data/users.db data/2019.rmpz

all: website

website: data/index/1 styles Cargo.lock
	cd server && cargo run --release
	cd style && npm start

Cargo.lock: Cargo.toml
	rm Cargo.lock; git submodule update --init --recursive
	cargo update

prepare_for_db_backup:
	rm -f data/*-shm data/*-wal
	ssh librs "killall -SIGINT sqlite3 reindex_crates; service crates-server restart"

remote_backup_data: prepare_for_db_backup
	# sqlite is surprisingly fragile when rsynced
	ssh librs "nice -n -1 sqlite3 /var/lib/crates-server/crate_data.db \".timeout 30000\" \".backup '/var/lib/crates-server/crate_data.db.bak'\""

remote_backup_derived: prepare_for_db_backup
	ssh librs "nice -n -1 sqlite3 /var/lib/crates-server/derived.db \".timeout 30000\" \".backup '/var/lib/crates-server/derived.db.bak'\""

backup_other_dbs: prepare_for_db_backup
	rsync -Praz librs:/var/lib/crates-server/ data/ --fuzzy --exclude=tarballs --exclude='crate_data.db*' --exclude='derived.db*' --exclude=tarballs --exclude='rustsec*' --exclude='debcargo*' --exclude=*-shm --exclude=*.bak --exclude=git --exclude=index --exclude=event_log.db --exclude='.*' --exclude='*.txt' --exclude='tag-synonyms.csv' --exclude='ablocklist.csv' --exclude=data

backup:
	make -j4 backup_y_u_no_parallel

pull_index:
	GIT_DIR=data/index git fetch origin +HEAD +HEAD:master --depth=1

backup_y_u_no_parallel: remote_backup_data backup_other_dbs remote_backup_derived pull_index
	rsync -Praz --remove-source-files --fuzzy --compare-dest=data 'librs:/var/lib/crates-server/*.db.bak' data/
	mv data/crate_data.db.bak data/crate_data.db
	mv data/derived.db.bak data/derived.db

	rsync -Pra librs:/var/lib/crates-server/ data/ --exclude=tarballs --exclude='crate_data.db*' --exclude='derived.db*' --exclude='rustsec*' --exclude='*-journal' --exclude='debcargo*' --exclude='*-shm' --exclude='*.mpbr' --exclude=*.bak --exclude=git --exclude=index --exclude=event_log.db --exclude='.*' --exclude='*.txt' --exclude='tag-synonyms.csv' --exclude='ablocklist.csv' --exclude=data

$(CACHE_FILES):
	if [ ! -d data/data.tar.xz -a -f data.tar.xz ]; then mv data.tar.xz data/; fi
	if [ ! -f data/data.tar.xz ]; then curl --fail --output data/data.tar.xz https://lib.rs/data/data.tar.xz; fi

	cd data; unxz < data.tar.xz | tar xv
	touch $@

compat_stats:
	# set autobins = true
	cargo run -r --bin compat_export -p builder | gzip -9 > all_supported_rust_versions.csv.gz
	rsync -P all_supported_rust_versions.csv.gz librs:/var/www/lib.rs/public/data/

download_stats:
	# set autobins = true
	cargo run -p datadump -r --bin downloads_csv
	zip -9 downloads_csv.zip downloads_20??.csv
	rsync -Pr downloads_csv.zip librs:/var/www/lib.rs/public/data/

repo_checks:
	find data/rust-repo-checks -type f | sort | tar cf rust-repo-checks.tar.xz --numeric-owner --no-acls --no-xattrs --no-fflags --xz --strip-components=1 --files-from=-
	rsync -P rust-repo-checks.tar.xz librs:/var/www/lib.rs/public/data/

styles: $(STYLES)

$(STYLES): style/node_modules/.bin/gulp
	cd style && npm run build

style/package.json:
	git submodule update --init --recursive

style/node_modules/.bin/gulp: style/package.json
	@echo Installing Sass
	cd style && npm install
	touch $@

data/index/1:
	@echo Getting crates index
	git submodule update --init

.PHONY: all download-caches styles clean clean-cache backup

clean:
	rm -rf style/public/*.css Cargo.lock
	git submodule update --init --recursive
	git submodule sync

