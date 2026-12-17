**E4. What the solvers did where Z3 finished**

| scenario | routers | rules | built-in solver alone: decisions | built-in solver alone: conflicts | Z3 | Z3: decisions | Z3: conflicts | Z3: simplex pivots | Z3: time per decision | Z3: peak memory | formula |
|---|---|---|---|---|---|---|---|---|---|---|---|
| fm2msrr | 50 | 350 | 234 | 0 | default | 373 | 0 | 225 | 65 µs | 19.9 MB | 26 kB |
| fm2msrr | 50 | 350 | 234 | 0 | difference logic | 373 | 0 | 0 | 67 µs | 20.5 MB | 26 kB |
| fm2msrr | 100 | 1,412 | 885 | 0 | default | 1,316 | 0 | 810 | 45 µs | 23.7 MB | 102 kB |
| fm2msrr | 100 | 1,412 | 885 | 0 | difference logic | 1,316 | 0 | 0 | 45 µs | 23.9 MB | 102 kB |
| fm2msrr | 142 | 3,258 | 2,015 | 0 | default | 2,909 | 0 | 1,785 | 40 µs | 29.9 MB | 241 kB |
| fm2msrr | 142 | 3,258 | 2,015 | 0 | difference logic | 2,909 | 0 | 0 | 43 µs | 29.6 MB | 241 kB |
| fm2msrr | 200 | 5,776 | 3,525 | 0 | default | 5,196 | 0 | 3,249 | 43 µs | 46.1 MB | 428 kB |
| fm2msrr | 200 | 5,776 | 3,525 | 0 | difference logic | 5,196 | 0 | 0 | 41 µs | 45.2 MB | 428 kB |
| fm2msrr | 320 | 16,655 | 9,397 | 0 | default | 19,552 | 0 | 11,877 | 34 µs | 95.5 MB | 1.2 MB |
| fm2msrr | 320 | 16,655 | 9,397 | 0 | difference logic | 19,552 | 0 | 0 | 24 µs | 90.6 MB | 1.2 MB |
| fm2msrr | 450 | 34,225 | 19,665 | 0 | default | 41,860 | 0 | 25,304 | 75 µs | 193.0 MB | 2.6 MB |
| fm2msrr | 450 | 34,225 | 19,665 | 0 | difference logic | 41,860 | 0 | 0 | 26 µs | 174.6 MB | 2.6 MB |
| fm2msrr | 640 | 66,112 | 37,760 | 0 | default | 79,290 | 0 | 48,615 | 154 µs | 348.7 MB | 5.0 MB |
| fm2msrr | 640 | 66,112 | 37,760 | 0 | difference logic | 79,290 | 0 | 0 | 28 µs | 329.1 MB | 5.0 MB |
| fm2msrr | 775 | 98,700 | 56,097 | 0 | default | 117,575 | 0 | 71,783 | 226 µs | 581.0 MB | 7.5 MB |
| fm2msrr | 775 | 98,700 | 56,097 | 0 | difference logic | 117,575 | 0 | 0 | 31 µs | 549.2 MB | 7.5 MB |
| fm2msrr | 1,000 | 155,907 | 92,137 | 0 | default | 194,822 | 0 | 116,166 | 352 µs | 788.5 MB | 12.1 MB |
| fm2msrr | 1,000 | 155,907 | 92,137 | 0 | difference logic | 194,822 | 0 | 0 | 30 µs | 710.1 MB | 12.1 MB |
| fm2msrr | 1,200 | 245,767 | 136,951 | 0 | default | 288,966 | 0 | 174,345 | 515 µs | 1,300.7 MB | 18.9 MB |
| fm2msrr | 1,200 | 245,767 | 136,951 | 0 | difference logic | 288,966 | 0 | 0 | 34 µs | 1,184.4 MB | 18.9 MB |
| fm2msrr | 1,415 | 317,798 | 183,352 | 0 | default | 388,776 | 0 | 237,479 | 692 µs | 1,558.0 MB | 25.0 MB |
| fm2msrr | 1,415 | 317,798 | 183,352 | 0 | difference logic | 388,776 | 0 | 0 | 32 µs | 1,435.3 MB | 25.0 MB |
| fm2msrr | 1,700 | 486,168 | 270,496 | 0 | default | 568,333 | 0 | 342,165 | 992 µs | 2,546.7 MB | 38.0 MB |
| fm2msrr | 1,700 | 486,168 | 270,496 | 0 | difference logic | 568,333 | 0 | 0 | 40 µs | 2,380.3 MB | 38.0 MB |
| fm2msrr | 2,000 | 673,242 | 372,789 | 0 | difference logic | 792,084 | 0 | 0 | 34 µs | 2,951.0 MB | 53.8 MB |
| fm2msrr | 2,300 | 885,173 | 498,011 | 0 | difference logic | 1,048,763 | 0 | 0 | 64 µs | 4,479.2 MB | 71.0 MB |
| fm2msrr | 2,600 | 1,120,939 | 627,762 | 0 | difference logic | 1,337,366 | 0 | 0 | 36 µs | 5,259.8 MB | 91.3 MB |
| fm2msrr | 3,000 | 1,517,430 | 834,168 | 0 | difference logic | 1,761,663 | 0 | 0 | 71 µs | 6,268.8 MB | 122.4 MB |
| fm2msrr | 3,500 | 2,050,086 | 1,115,064 | 0 | difference logic | 2,340,919 | 0 | 0 | 69 µs | 9,445.0 MB | 164.9 MB |
| fm2msrr | 4,000 | 2,738,279 | 1,495,012 | 0 | difference logic | 3,167,824 | 0 | 0 | 41 µs | 11,554.8 MB | 222.3 MB |
| fm2scrr | 50 | 230 | 230 | 0 | default | 460 | 0 | 230 | 87 µs | 19.8 MB | 20 kB |
| fm2scrr | 50 | 230 | 230 | 0 | difference logic | 460 | 0 | 0 | 51 µs | 20.4 MB | 20 kB |
| fm2scrr | 100 | 846 | 846 | 0 | default | 1,692 | 0 | 846 | 30 µs | 23.2 MB | 71 kB |
| fm2scrr | 100 | 846 | 846 | 0 | difference logic | 1,692 | 0 | 0 | 27 µs | 23.4 MB | 71 kB |
| fm2scrr | 142 | 1,869 | 1,869 | 0 | default | 3,738 | 0 | 1,869 | 24 µs | 28.3 MB | 159 kB |
| fm2scrr | 142 | 1,869 | 1,869 | 0 | difference logic | 3,738 | 0 | 0 | 22 µs | 27.9 MB | 159 kB |
| fm2scrr | 200 | 3,770 | 3,770 | 0 | default | 7,540 | 0 | 3,770 | 26 µs | 45.1 MB | 325 kB |
| fm2scrr | 200 | 3,770 | 3,770 | 0 | difference logic | 7,540 | 0 | 0 | 22 µs | 44.5 MB | 325 kB |
| fm2scrr | 320 | 9,680 | 9,680 | 0 | default | 19,360 | 0 | 9,680 | 30 µs | 88.8 MB | 844 kB |
| fm2scrr | 320 | 9,680 | 9,680 | 0 | difference logic | 19,360 | 0 | 0 | 19 µs | 82.5 MB | 844 kB |
| fm2scrr | 450 | 19,170 | 19,170 | 0 | default | 38,340 | 0 | 19,170 | 61 µs | 161.5 MB | 1.7 MB |
| fm2scrr | 450 | 19,170 | 19,170 | 0 | difference logic | 38,340 | 0 | 0 | 20 µs | 151.4 MB | 1.7 MB |
| fm2scrr | 640 | 38,816 | 38,816 | 0 | default | 77,632 | 0 | 38,816 | 142 µs | 319.1 MB | 3.5 MB |
| fm2scrr | 640 | 38,816 | 38,816 | 0 | difference logic | 77,632 | 0 | 0 | 21 µs | 294.8 MB | 3.5 MB |
| fm2scrr | 775 | 56,595 | 56,595 | 0 | default | 113,190 | 0 | 56,595 | 194 µs | 404.9 MB | 5.1 MB |
| fm2scrr | 775 | 56,595 | 56,595 | 0 | difference logic | 113,190 | 0 | 0 | 21 µs | 371.0 MB | 5.1 MB |
| fm2scrr | 1,000 | 94,850 | 94,850 | 0 | default | 189,700 | 0 | 94,850 | 322 µs | 689.8 MB | 8.6 MB |
| fm2scrr | 1,000 | 94,850 | 94,850 | 0 | difference logic | 189,700 | 0 | 0 | 21 µs | 636.6 MB | 8.6 MB |
| fm2scrr | 1,200 | 136,620 | 136,620 | 0 | default | 273,240 | 0 | 136,620 | 451 µs | 1,160.8 MB | 12.5 MB |
| fm2scrr | 1,200 | 136,620 | 136,620 | 0 | difference logic | 273,240 | 0 | 0 | 24 µs | 1,073.7 MB | 12.5 MB |
| fm2scrr | 1,415 | 189,363 | 189,363 | 0 | default | 378,726 | 0 | 189,363 | 620 µs | 1,375.9 MB | 17.4 MB |
| fm2scrr | 1,415 | 189,363 | 189,363 | 0 | difference logic | 378,726 | 0 | 0 | 23 µs | 1,263.3 MB | 17.4 MB |
| fm2scrr | 1,700 | 274,295 | 274,295 | 0 | default | 548,590 | 0 | 274,295 | 878 µs | 2,342.1 MB | 25.6 MB |
| fm2scrr | 1,700 | 274,295 | 274,295 | 0 | difference logic | 548,590 | 0 | 0 | 29 µs | 2,179.0 MB | 25.6 MB |
| fm2scrr | 2,000 | 379,700 | 379,700 | 0 | difference logic | 759,400 | 0 | 0 | 27 µs | 2,523.8 MB | 35.9 MB |
| fm2scrr | 2,300 | 502,205 | 502,205 | 0 | difference logic | 1,004,410 | 0 | 0 | 25 µs | 3,054.0 MB | 47.7 MB |
| fm2scrr | 2,600 | 641,810 | 641,810 | 0 | difference logic | 1,283,620 | 0 | 0 | 51 µs | 4,625.6 MB | 61.3 MB |
| fm2scrr | 3,000 | 854,550 | 854,550 | 0 | difference logic | 1,709,100 | 0 | 0 | 27 µs | 5,627.0 MB | 82.0 MB |
| fm2scrr | 3,500 | 1,163,225 | 1,163,225 | 0 | difference logic | 2,326,450 | 0 | 0 | 99 µs | 8,757.0 MB | 111.9 MB |
| fm2scrr | 4,000 | 1,519,400 | 1,519,400 | 0 | difference logic | 3,038,800 | 0 | 0 | 34 µs | 9,991.0 MB | 146.8 MB |
| fm2scrr | 4,500 | 1,919,026 | 1,919,026 | 0 | difference logic | 3,838,052 | 0 | 0 | 30 µs | 11,956.3 MB | 185.7 MB |

Decisions, conflicts and pivots as the solvers count them (Z3: `-st`). Z3's time per decision is its whole time over its decisions; its peak memory is its own statistic; the formula is the size of the SMT-LIB file.
